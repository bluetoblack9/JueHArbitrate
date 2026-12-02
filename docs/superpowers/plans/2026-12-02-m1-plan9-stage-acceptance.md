# M1.4 阶段验收与签收实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**目标**　闭环 M1（Provider 层）遗留的测试稳定性、工具端点超时复核、跨 Provider 请求序列化确定性断言与双门控手动在线冒烟入口，完成 M1.0–M1.4 全量验收签收、契约/偏差总表归档及上游文档回写。

**架构**　本阶段不改变既有生产依赖与对外稳定契约：修复共享回环测试设施 `tests/support/mock_http.rs` 在客户端提前断连时的写端信号竞态；在 `arbitrate-deepseek` 补齐批 D 工具端点专项超时与跨端点序列化确定性集成测试；在 `arbitrate-llm` 补齐四类 Provider 请求序列化确定性集成测试；在双 crate 各自提供永不进 CI 的 `#[ignore]` 手动双门控在线冒烟入口（脱敏错误摘要，覆盖 DeepSeek Chat/ChatStream、Files/ASR/TTS 与 OpenCode 目录/正式 Chat Completions 路由）；最后在冻结实现 SHA 通过三平台原生 CI 后归档 M1.0–M1.4 证据、发起 PR 合并，并在合并后同步本地 `main`、清理分支及回写仓库外父级文档。

**技术栈**　Rust 1.90.0、edition 2024、现有 reqwest/rustls、Tokio、Serde、serde_json 与标准库。

## 全局约束

- 计划基线为 `bef97c72aec2da6f07547eebeed37a4ee5899f11`（PR #8 合并提交，M1.3 批 F 签收）。功能分支为 `feat/m1-stage-acceptance`。规格见工作区父级 `plans/m1-providers.md` 的 §1、§2（M1.4 阶段验收，共 16 项）、§3、§4 与总纲 `seek-rust-rewrite-plan.md` Global Constraints，已有 Rust 验收记录见 [M1 Provider 契约](../../m1-provider-contract.md)。
- 静态参考为 `cb27b90d2979f5f840526100b28ade586d034df9`（[上游锁定参照](../../../UPSTREAM-REFERENCE.txt)）。严禁运行 Go 工具链或 Go 二进制，所有自动化验证使用 Rust 回环测试与合成凭据。
- `Cargo.lock`、冻结 `assets/`、所有 `Cargo.toml` 及 `crates/arbitrate-core/` 在本阶段保持零差异。`arbitrate-deepseek` 与 `arbitrate-llm` 各自仅依赖本地 `arbitrate-core`，双向依赖隔离与 `cargo-deny` 门禁继续生效。
- 在线冒烟与 OpenCode 网关计费资格验证（`SEEK_SMOKE=1` + `DEEPSEEK_API_KEY`、`SEEK_SMOKE=1` + `OPENCODE_API_KEY`）必须标记 `#[ignore]` 并做环境变量双门控（`SEEK_SMOKE` 精确等于 `"1"`），**永不进 CI**。失败日志只允许打印固定文案、错误类别与 HTTP 状态码，禁止打印 `ApiError::message`、原始响应正文、原始 `finish_reason` 详情或凭据。未运行、请求失败或缺少网关计费来源证据时，相关项必须显式登记为「未验证」。
- 所有 Cargo 命令必须带 `--locked`，查询 GitHub Actions/PR 统一使用 `gh --repo bluetoblack9/JueHArbitrate --json ... --jq ...`，禁止使用 `python3 -c` 解析 JSON。
- 先执行 Task 1（修复共享 `mock_http` 竞态）；Task 2、Task 3、Task 4 相互独立可并行实施；Task 5 依赖前四项全部提交并冻结实现 SHA 后执行。主模型复核全部 diff、本地门禁、三平台 CI 与归档签收。以下命令从 `arbitrate-rs/` 仓库根执行。

## 执行前核对

从已同步的 `main` 切出功能分支 `feat/m1-stage-acceptance`。在 Task 5 三平台 CI 通过前，**不要**提交本计划文件。

```sh
git switch main
git pull --ff-only origin main
git merge-base --is-ancestor bef97c72aec2da6f07547eebeed37a4ee5899f11 HEAD
git switch -c feat/m1-stage-acceptance
git status --short --branch
```

## 文件分工

| Task | 修改 / 新增文件 | 职责与验收重点 |
| --- | --- | --- |
| 1　修复 `SseUntilDisconnect` 断连竞争 | 修改 `tests/support/mock_http.rs`、`tests/mock_http_selftest.rs` | 客户端在读到首个完整 SSE 分块后断开且尚有大量未发分块时，服务端写端 `BrokenPipe`/`ConnectionReset`/`ConnectionAborted` 立即触发 `disconnected` 且未发出 `body_sent`，消除 Linux CI 在 `anthropic_error_event_is_terminal_and_redacted` 的偶发失败 |
| 2　DeepSeek 工具端点专项超时复核 | 新增 `crates/arbitrate-deepseek/tests/tool_timeouts.rs` | 覆盖 `fim`、`search`、`asr`、`tts` 四端点响应头超时耗尽（恰 2 次尝试 + URL 脱敏）、首轮超时次轮恢复（含 ASR 两次 multipart 文件元数据与原始音频逐字节核对），以及 `fim`/`tts` 正文读流超时 |
| 3　跨 Provider 请求序列化确定性断言 | 新增 `crates/arbitrate-deepseek/tests/wire_determinism.rs`、`crates/arbitrate-llm/tests/wire_determinism.rs` | 对照固定 Rust 黄金样例验证键序与字段，覆盖 DeepSeek `chat`/`chat_stream`/`fim`/`search`/`tts` 跨独立客户端实际发送字节，以及 LLM 四类适配器跨实例一致、OpenAI 与 Compatible 正文一致和 `x-opencode-session` 有无两种场景 |
| 4　手动双门控在线冒烟测试入口 | 新增 `crates/arbitrate-deepseek/tests/smoke_manual.rs`、`crates/arbitrate-llm/tests/opencode_smoke_manual.rs` | 正常 CI 仅运行离线门控单测（精确匹配 `SEEK_SMOKE="1"`）及合成凭据脱敏失败回归；`#[ignore]` 入口提供 DeepSeek Chat/ChatStream 与 Files/ASR/TTS 冒烟，以及 OpenCode 正式 `/inference/go/openai/v1/chat/completions` 路由 + `--release` UA 资格验证入口 |
| 5　M1.4 全量签收、归档、PR 合并与父级回写 | 仓库内：`docs/m1-provider-contract.md`、`docs/deferred.md`、本计划、`docs/archive/m1-stage-acceptance/README.md` 与计划快照；仓库外父级：`../plans/m1-providers.md`、`../plans/m0-scaffold-core.md`、`../seek-rust-rewrite-plan.md` | 冻结实现 SHA → 三平台 CI → 先归档实现 SHA 与 CI（标明 PR 待创建）→ 发起 PR 并 merge commit 合并 → 核验实现与归档均入 `main` 后删分支 → 单独回写并记录仓库外父级文档最终状态 |

---

### Task 1：修复 `mock_http::SseUntilDisconnect` 写端断连竞争

**文件**
- 修改：`tests/support/mock_http.rs`（`Reply::SseUntilDisconnect` 分支）
- 修改：`tests/mock_http_selftest.rs`

**接口契约**
- 消费：`Reply::SseUntilDisconnect { chunks, body_sent, disconnected }` 现有枚举形状不变，所有调用方（`openai.rs`、`anthropic.rs`、`gemini.rs`、`stream.rs`、`tts.rs`）零改动。
- 保证：当客户端在服务端写入 `chunks` 期间关闭 TCP 连接导致 `write_sse_chunk` 返回 `BrokenPipe`、`ConnectionReset` 或 `ConnectionAborted` 时，服务端立即向 `disconnected` 发送 `()` 并正常返回 `Ok(())`，且不发送 `body_sent`。

- [x] **步骤 1　编写失败的回环自测（RED）**

在 `tests/mock_http_selftest.rs` 末尾追加以下用例：服务端准备 1 个首分块 + 128 个 64 KiB 尾分块（8 MiB，远超内核 TCP 缓冲），并传入 `body_sent` 通道；客户端循环读取直到收到完整的首个 SSE 分块 `"data: first\n\n"` 后立即关闭连接，断言 `disconnected_rx` 收到 `Ok(())` 且 `body_sent_rx` 收到 `Err(RecvTimeoutError::Disconnected)`（证明断开时仍有分块未发完，通知确实来自写端断连路径）。

```rust
#[test]
fn sse_until_disconnect_reports_disconnect_during_chunk_writes() {
    let (body_sent_tx, body_sent_rx) = std::sync::mpsc::channel();
    let (disconnected_tx, disconnected_rx) = std::sync::mpsc::channel();
    let mut chunks = vec!["data: first\n\n".to_owned()];
    chunks.extend((0..128).map(|_| format!("data: {}\n\n", "x".repeat(64 * 1024))));
    let m = MockHttp::start(vec![Reply::SseUntilDisconnect {
        chunks,
        body_sent: Some(body_sent_tx),
        disconnected: disconnected_tx,
    }]);

    let mut client = TcpStream::connect(m.addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client
        .write_all(b"GET /sse-drop HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();

    let mut received = Vec::new();
    let mut buf = [0u8; 256];
    while !received
        .windows(b"data: first\n\n".len())
        .any(|window| window == b"data: first\n\n")
    {
        let n = client.read(&mut buf).unwrap();
        assert!(n > 0, "server closed before sending first SSE chunk");
        received.extend_from_slice(&buf[..n]);
    }
    drop(client);

    disconnected_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("peer disconnect during chunk writes must notify disconnected channel");
    assert!(matches!(
        body_sent_rx.recv_timeout(Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    ));
}
```

- [x] **步骤 2　运行 RED**

```sh
cargo test --locked --test mock_http_selftest sse_until_disconnect_reports_disconnect_during_chunk_writes
```

预期失败：`peer disconnect during chunk writes must notify disconnected channel: Disconnected`（写大块数据时触发 `BrokenPipe`/`ConnectionReset`，旧实现提前返回错误而未发送 `disconnected` 信号）。

- [x] **步骤 3　修复 `tests/support/mock_http.rs`**

将 `tests/support/mock_http.rs` 中 `Reply::SseUntilDisconnect` 分支替换为如下实现：

```rust
        Reply::SseUntilDisconnect {
            chunks,
            body_sent,
            disconnected,
        } => {
            write_sse_headers(&mut stream)?;
            for chunk in chunks {
                if let Err(error) = write_sse_chunk(&mut stream, &chunk) {
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                    ) {
                        let _ = disconnected.send(());
                        return Ok(());
                    }
                    return Err(error);
                }
            }
            if let Some(body_sent) = body_sent {
                let _ = body_sent.send(());
            }
            let closed = match stream.read(&mut [0]) {
                Ok(0) => true,
                Ok(_) => false,
                Err(error) => matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                ),
            };
            if closed {
                let _ = disconnected.send(());
            }
            Ok(())
        }
```

- [x] **步骤 4　运行 GREEN 与关联回归**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --locked --test mock_http_selftest
cargo test -p arbitrate-llm --locked --test anthropic --test openai --test gemini
cargo test -p arbitrate-deepseek --locked --test stream --test tts
git diff --check
```

预期 `mock_http_selftest` 7 项全部通过，所有使用 `SseUntilDisconnect` 的测试全部通过。

- [x] **步骤 5　提交**

```sh
git add -- tests/support/mock_http.rs tests/mock_http_selftest.rs
git commit -m "fix(test): 修复回环 SSE 写端断连时的通知竞争"
```

---

### Task 2：补齐 DeepSeek 工具端点（FIM / Search / ASR / TTS）专项超时回归

**文件**
- 创建：`crates/arbitrate-deepseek/tests/tool_timeouts.rs`

**接口契约**
- 消费：`arbitrate_deepseek::{Client, Error, FimRequest, SearchRequest, TtsRequest}` 与共享 `tests/support/mock_http.rs`。
- 验收不变量：
  1. `fim`、`search`、`asr`、`tts` 均遵守单层重试预算（最多 2 次 HTTP 尝试）；两次均超时时返回 `Error::Exhausted { attempts: 2, source }`，其中 `source` 为 `Error::Transport(err)`、`err.is_timeout() == true` 且 `err.url().is_none()`。
  2. 首轮响应头超时、次轮 200 时四端点均能恢复，且请求次数恰为 2；JSON 端点断言两次 `raw_body` 逐字节一致，ASR 端点复用 multipart 断言分别核对两次请求的 `Content-Disposition`、`Content-Type` 与原始音频字节，允许 boundary 不同。
  3. 正文读流阶段超限时（`Reply::PausedSse` 发送部分字节后挂起超过客户端超时），`fim` 与 `tts` 均触发超时错误并走同一重试预算，不永久阻塞。

- [x] **步骤 1　编写工具端点专项超时测试**

创建 `crates/arbitrate-deepseek/tests/tool_timeouts.rs`：

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::future;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_deepseek::{Client, Error, FimRequest, SearchRequest, TtsRequest};
use mock_http::{MockHttp, Recorded, Reply};
use tokio::sync::watch;

const SHORT_TIMEOUT: Duration = Duration::from_millis(150);
const TEST_GUARD: Duration = Duration::from_secs(5);
const OGG_AUDIO: &[u8] = b"OggS\x00\x02fixture-audio";
const TTS_AUDIO: &[u8] = b"\x00\xff\x10\x20";

struct ReleaseGuard(Arc<(Mutex<bool>, Condvar)>);

impl ReleaseGuard {
    fn new() -> (Self, Arc<(Mutex<bool>, Condvar)>) {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        (Self(gate.clone()), gate)
    }
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

fn client(server: &MockHttp, timeout: Duration) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        timeout,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        future::ready(())
    })
}

fn assert_exhausted_timeout(error: Error) {
    match error {
        Error::Exhausted { attempts, source } => {
            assert_eq!(attempts, 2);
            match *source {
                Error::Transport(err) => {
                    assert!(err.is_timeout(), "expected timeout transport error: {err}");
                    assert!(err.url().is_none(), "transport error must redact URL");
                }
                other => panic!("expected Transport timeout cause, got {other:?}"),
            }
        }
        other => panic!("expected Exhausted after 2 timeouts, got {other:?}"),
    }
}

fn assert_asr_multipart(request: &Recorded, filename: &str, audio: &[u8]) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/v1/tools/asr");
    let header = |key: &str| {
        request
            .headers
            .iter()
            .find(|(name, _)| name == key)
            .unwrap()
            .1
            .as_slice()
    };
    assert_eq!(header("authorization"), b"Bearer fixture-key");
    let boundary = std::str::from_utf8(header("content-type"))
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let start = format!("--{boundary}\r\n");
    let end = format!("\r\n--{boundary}--\r\n");
    let part = request.raw_body.strip_prefix(start.as_bytes()).unwrap();
    let split = part
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap();
    let headers = std::str::from_utf8(&part[..split]).unwrap();
    assert!(headers.lines().any(|line| {
        line == format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"")
    }));
    assert!(
        headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("content-type: application/octet-stream"))
    );
    assert_eq!(
        part[split + 4..].strip_suffix(end.as_bytes()).unwrap(),
        audio
    );
}

#[tokio::test]
async fn tool_endpoints_exhaust_two_attempts_on_header_timeout() {
    // 1. FIM
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = FimRequest {
            prompt: "fn main() {".into(),
            ..FimRequest::default()
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).fim(&request, &mut cancel),
        )
        .await
        .expect("fim timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // 2. Search
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = SearchRequest {
            query: "rust".into(),
            count: 3,
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).search(&request, &mut cancel),
        )
        .await
        .expect("search timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // 3. ASR
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).asr(OGG_AUDIO, &mut cancel),
        )
        .await
        .expect("asr timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // 4. TTS
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = TtsRequest {
            text: "hello".into(),
            voice_id: String::new(),
            format: String::new(),
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).tts(&request, &mut cancel),
        )
        .await
        .expect("tts timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn tool_endpoints_recover_on_second_attempt_after_header_timeout() {
    // 1. FIM
    {
        let (_guard, release) = ReleaseGuard::new();
        let body = r#"{"id":"cmpl-1","choices":[{"index":0,"text":"ok","finish_reason":"stop"}]}"#;
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Json {
                status: 200,
                body: body.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = FimRequest {
            prompt: "prefix".into(),
            ..FimRequest::default()
        };
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).fim(&request, &mut cancel),
        )
        .await
        .expect("fim retry must complete")
        .unwrap();
        assert_eq!(response.choices[0].text, "ok");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }

    // 2. Search
    {
        let (_guard, release) = ReleaseGuard::new();
        let body = r#"{"results":[{"title":"Recovered","url":"https://fixture.invalid"}]}"#;
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Json {
                status: 200,
                body: body.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = SearchRequest {
            query: "timeout".into(),
            count: 1,
        };
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).search(&request, &mut cancel),
        )
        .await
        .expect("search retry must complete")
        .unwrap();
        assert_eq!(response.results[0].title, "Recovered");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }

    // 3. ASR
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Json {
                status: 200,
                body: r#"{"request_id":"asr-1","text":"ok","duration_ms":500}"#.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).asr(OGG_AUDIO, &mut cancel),
        )
        .await
        .expect("asr retry must complete")
        .unwrap();
        assert_eq!(response.text, "ok");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_asr_multipart(&requests[0], "audio.ogg", OGG_AUDIO);
        assert_asr_multipart(&requests[1], "audio.ogg", OGG_AUDIO);
    }

    // 4. TTS
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Bytes {
                content_type: "application/octet-stream".into(),
                body: TTS_AUDIO.to_vec(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = TtsRequest {
            text: "ok".into(),
            voice_id: String::new(),
            format: String::new(),
        };
        let audio = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).tts(&request, &mut cancel),
        )
        .await
        .expect("tts retry must complete")
        .unwrap();
        assert_eq!(audio, TTS_AUDIO);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }
}

#[tokio::test]
async fn tool_endpoints_timeout_during_stalled_body_read() {
    // FIM mid-body stall recovers on attempt 2.
    {
        let (_guard, release) = ReleaseGuard::new();
        let body =
            r#"{"id":"cmpl-2","choices":[{"index":0,"text":"done","finish_reason":"stop"}]}"#;
        let server = MockHttp::start(vec![
            Reply::PausedSse {
                first: r#"{"id":"partial"#.into(),
                release,
            },
            Reply::Json {
                status: 200,
                body: body.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = FimRequest {
            prompt: "mid-body".into(),
            ..FimRequest::default()
        };
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).fim(&request, &mut cancel),
        )
        .await
        .expect("fim mid-body timeout must recover")
        .unwrap();
        assert_eq!(response.choices[0].text, "done");
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // TTS mid-body stall on both attempts exhausts with Timeout.
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedSse {
                first: "part".into(),
                release: release.clone(),
            },
            Reply::PausedSse {
                first: "part".into(),
                release,
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = TtsRequest {
            text: "mid-body".into(),
            voice_id: String::new(),
            format: String::new(),
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).tts(&request, &mut cancel),
        )
        .await
        .expect("tts mid-body timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
}
```

- [x] **步骤 2　运行验证**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings
cargo test -p arbitrate-deepseek --locked --test tool_timeouts
git diff --check
```

预期 3 项超时测试全部通过，零 Clippy 警告。

- [x] **步骤 3　提交**

```sh
git add -- crates/arbitrate-deepseek/tests/tool_timeouts.rs
git commit -m "test(deepseek): 补充工具端点响应头与正文超时回归"
```

---

### Task 3：补齐跨 Provider 请求序列化确定性与稳定键序回归

**文件**
- 创建：`crates/arbitrate-deepseek/tests/wire_determinism.rs`
- 创建：`crates/arbitrate-llm/tests/wire_determinism.rs`

**接口契约**
- 消费：
  - `arbitrate_deepseek::{Client, FimRequest, SearchRequest, TtsRequest, strip_reasoning_content, wire::*}`
  - `arbitrate_llm::{AnthropicProvider, ChatRequest, CompatibleProvider, GeminiProvider, Message, OpenAiProvider, Provider, ToolCall, ToolDef, transport::TransportClient}`
- 验收不变量：
  1. 对照固定 Rust 黄金字节样例断言键序与字段，不依赖“同进程两次输出相等”的自证。
  2. DeepSeek 覆盖直接编码与独立客户端实际发送的 `chat`、`chat_stream`、`fim`、`search`、`tts` 原始请求字节。
  3. LLM 覆盖 OpenAI、Compatible、Anthropic、Gemini 四类适配器对照黄金字节样例的键序校验、OpenAI 与 Compatible 逐字节一致断言，以及非空与空 `session_id` 两种场景下 `x-opencode-session` 请求头的精确值与缺席。

- [x] **步骤 1　创建 `crates/arbitrate-deepseek/tests/wire_determinism.rs`**

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::time::Duration;

use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall};
use arbitrate_deepseek::wire::{
    ChatRequest, MODEL_V41_FLASH, ResponseFormat, SAFETY_CHECK_HIGH, SafetyCheck, StreamOptions,
    ThinkingMode, Tool, ToolFunction, encode_chat,
};
use arbitrate_deepseek::{
    Client, FimRequest, SearchRequest, TTS_AUDIO_WAV, TTS_VOICE_STELLA, TtsRequest,
    strip_reasoning_content,
};
use mock_http::{MockHttp, Reply};
use serde_json::json;
use tokio::sync::watch;

const GOLDEN_CHAT_NON_STREAM: &[u8] = br#"{"model":"deepseek-flash","messages":[{"role":"system","content":"Stay concise."},{"role":"user","content":[{"type":"text","text":"Review these assets."},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},{"type":"file","file_id":"file-123"}]},{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"a\":1,\"b\":2}"}}],"reasoning_content":"keep-with-tool-call"},{"role":"tool","content":"found","name":"lookup","tool_call_id":"call_1"},{"role":"assistant","content":"Done."}],"temperature":0.25,"top_p":0.9,"max_tokens":2048,"tools":[{"type":"function","function":{"name":"alpha","description":"First tool","parameters":{"properties":{"x":{"type":"string"}},"type":"object"}}},{"type":"function","function":{"name":"beta","description":"Second tool","parameters":{"properties":{"n":{"type":"integer"}},"type":"object"}}}],"tool_choice":"auto","response_format":{"type":"text"},"stream_options":{"include_usage":true},"thinking":{"type":"enabled"},"reasoning_effort":"high","safety_check":{"level":"high"}}"#;

const GOLDEN_CHAT_STREAM: &[u8] = br#"{"model":"deepseek-flash","messages":[{"role":"system","content":"Stay concise."},{"role":"user","content":[{"type":"text","text":"Review these assets."},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},{"type":"file","file_id":"file-123"}]},{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"a\":1,\"b\":2}"}}],"reasoning_content":"keep-with-tool-call"},{"role":"tool","content":"found","name":"lookup","tool_call_id":"call_1"},{"role":"assistant","content":"Done."}],"stream":true,"temperature":0.25,"top_p":0.9,"max_tokens":2048,"tools":[{"type":"function","function":{"name":"alpha","description":"First tool","parameters":{"properties":{"x":{"type":"string"}},"type":"object"}}},{"type":"function","function":{"name":"beta","description":"Second tool","parameters":{"properties":{"n":{"type":"integer"}},"type":"object"}}}],"tool_choice":"auto","response_format":{"type":"text"},"stream_options":{"include_usage":true},"thinking":{"type":"enabled"},"reasoning_effort":"high","safety_check":{"level":"high"}}"#;

const GOLDEN_FIM: &[u8] =
    br#"{"model":"deepseek-flash","prompt":"fn f()","suffix":"}","max_tokens":32,"temperature":0.0,"stop":["\n"]}"#;
const GOLDEN_SEARCH: &[u8] = br#"{"query":"arbitrate","count":5}"#;
const GOLDEN_TTS: &str = r#"{"text":"测试","voice_id":"stella","format":"wav"}"#;

fn complex_chat_request(stream: bool) -> ChatRequest {
    let raw_history = vec![
        Message {
            role: "system".into(),
            content: "Stay concise.".into(),
            reasoning_content: "must-strip-system".into(),
            predicted_next: "must-strip-prediction".into(),
            ..Message::default()
        },
        Message {
            role: "user".into(),
            content: "Review these assets.".into(),
            images: vec![ImagePart {
                asset: "img-a".into(),
                url: "data:image/png;base64,AA==".into(),
            }],
            files: vec![FilePart {
                asset: "doc-a".into(),
                file_id: "file-123".into(),
                expires_at: 0,
                purpose: "text_recognition".into(),
            }],
            predicted_next: "must-strip-user".into(),
            ..Message::default()
        },
        Message {
            role: "assistant".into(),
            content: String::new(),
            reasoning_content: "keep-with-tool-call".into(),
            predicted_next: "must-strip-assistant".into(),
            tool_calls: vec![ToolCall {
                index: Some(0),
                id: "call_1".into(),
                kind: "function".into(),
                name: "lookup".into(),
                arguments: r#"{"a":1,"b":2}"#.into(),
            }],
            ..Message::default()
        },
        Message {
            role: "tool".into(),
            content: "found".into(),
            name: "lookup".into(),
            tool_call_id: "call_1".into(),
            reasoning_content: "must-strip-tool".into(),
            ..Message::default()
        },
        Message {
            role: "assistant".into(),
            content: "Done.".into(),
            reasoning_content: "must-strip-plain-assistant".into(),
            ..Message::default()
        },
    ];
    let prepared = strip_reasoning_content(&raw_history);
    assert_eq!(raw_history[0].predicted_next, "must-strip-prediction");
    assert_eq!(prepared[2].reasoning_content, "keep-with-tool-call");
    assert!(prepared[4].reasoning_content.is_empty());

    ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: prepared,
        stream,
        temperature: Some(0.25),
        top_p: Some(0.9),
        max_tokens: 2048,
        tools: vec![
            Tool {
                kind: "function".into(),
                function: ToolFunction {
                    name: "alpha".into(),
                    description: "First tool".into(),
                    parameters: Some(
                        json!({"type": "object", "properties": {"x": {"type": "string"}}}),
                    ),
                },
            },
            Tool {
                kind: "function".into(),
                function: ToolFunction {
                    name: "beta".into(),
                    description: "Second tool".into(),
                    parameters: Some(
                        json!({"type": "object", "properties": {"n": {"type": "integer"}}}),
                    ),
                },
            },
        ],
        tool_choice: Some(json!("auto")),
        response_format: Some(ResponseFormat {
            kind: "text".into(),
        }),
        stream_options: Some(StreamOptions {
            include_usage: true,
        }),
        thinking: Some(ThinkingMode {
            kind: "enabled".into(),
        }),
        reasoning_effort: "high".into(),
        safety_check: Some(SafetyCheck {
            level: SAFETY_CHECK_HIGH.into(),
        }),
    }
}

#[test]
fn deepseek_chat_request_encoding_matches_fixed_golden_bytes() {
    for _ in 0..8 {
        assert_eq!(
            encode_chat(&complex_chat_request(false)).unwrap(),
            GOLDEN_CHAT_NON_STREAM
        );
        assert_eq!(
            encode_chat(&complex_chat_request(true)).unwrap(),
            GOLDEN_CHAT_STREAM
        );
    }
}

#[tokio::test]
async fn deepseek_all_json_endpoints_send_exact_golden_bytes_across_fresh_clients() {
    let chat_body = concat!(
        r#"{"id":"chat-1","choices":[{"index":0,"#,
        r#""message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#,
    );
    let chat_reply = || Reply::Json {
        status: 200,
        body: chat_body.into(),
    };
    let stream_chunk = concat!(
        r#"data: {"choices":[{"index":0,"#,
        r#""delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
        "\n\n",
    );
    let stream_reply = || Reply::Sse {
        chunks: vec![stream_chunk.into(), "data: [DONE]\n\n".into()],
        delay_ms: 0,
    };
    let server = MockHttp::start(vec![
        chat_reply(),
        chat_reply(),
        stream_reply(),
        stream_reply(),
        Reply::Json {
            status: 200,
            body: r#"{"choices":[{"text":"a"}]}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"choices":[{"text":"a"}]}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"results":[]}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"results":[]}"#.into(),
        },
        Reply::Bytes {
            content_type: "application/octet-stream".into(),
            body: b"wav".to_vec(),
        },
        Reply::Bytes {
            content_type: "application/octet-stream".into(),
            body: b"wav".to_vec(),
        },
    ]);
    let make_client = || {
        Client::with_options(
            "fixture-key".into(),
            format!("http://{}/proxy", server.addr).parse().unwrap(),
            Duration::from_secs(5),
            reqwest::Client::builder().no_proxy(),
        )
        .unwrap()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let chat_req = complex_chat_request(true);
    let stream_req = complex_chat_request(false);
    let fim = FimRequest {
        prompt: "fn f()".into(),
        suffix: "}".into(),
        max_tokens: 32,
        temperature: Some(0.0),
        stop: vec!["\n".into()],
        ..FimRequest::default()
    };
    let search = SearchRequest {
        query: "arbitrate".into(),
        count: 5,
    };
    let tts = TtsRequest {
        text: "测试".into(),
        voice_id: TTS_VOICE_STELLA.into(),
        format: TTS_AUDIO_WAV.into(),
    };

    for _ in 0..2 {
        make_client().chat(&chat_req, &mut cancel).await.unwrap();
    }
    for _ in 0..2 {
        let mut events = make_client()
            .chat_stream(&stream_req, cancel.clone())
            .await
            .unwrap();
        while events.recv().await.is_some() {}
    }
    for _ in 0..2 {
        make_client().fim(&fim, &mut cancel).await.unwrap();
    }
    for _ in 0..2 {
        make_client().search(&search, &mut cancel).await.unwrap();
    }
    for _ in 0..2 {
        make_client().tts(&tts, &mut cancel).await.unwrap();
    }

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 10);
    assert_eq!(requests[0].raw_body, GOLDEN_CHAT_NON_STREAM);
    assert_eq!(requests[1].raw_body, GOLDEN_CHAT_NON_STREAM);
    assert_eq!(requests[2].raw_body, GOLDEN_CHAT_STREAM);
    assert_eq!(requests[3].raw_body, GOLDEN_CHAT_STREAM);
    assert_eq!(requests[4].raw_body, GOLDEN_FIM);
    assert_eq!(requests[5].raw_body, GOLDEN_FIM);
    assert_eq!(requests[6].raw_body, GOLDEN_SEARCH);
    assert_eq!(requests[7].raw_body, GOLDEN_SEARCH);
    assert_eq!(requests[8].raw_body, GOLDEN_TTS.as_bytes());
    assert_eq!(requests[9].raw_body, GOLDEN_TTS.as_bytes());
}
```

- [x] **步骤 2　创建 `crates/arbitrate-llm/tests/wire_determinism.rs`**

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::time::Duration;

use arbitrate_llm::transport::TransportClient;
use arbitrate_llm::{
    AnthropicProvider, ChatRequest, CompatibleProvider, GeminiProvider, Message, OpenAiProvider,
    Provider, ToolCall, ToolDef,
};
use mock_http::{MockHttp, Recorded, Reply};
use reqwest::{Url, header::HeaderMap};
use serde_json::json;
use tokio::sync::watch;

const GOLDEN_OPENAI: &[u8] = br#"{"model":"fixture-model","messages":[{"role":"system","content":"System instruction."},{"role":"user","content":"Inspect item."},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"id\":9007199254740993,\"q\":\"rust\"}"}}]},{"role":"tool","content":"result-1","tool_call_id":"call_1","name":"lookup"}],"max_tokens":1024,"tools":[{"type":"function","function":{"name":"lookup","description":"Look up an item","parameters":{"properties":{"id":{"type":"integer"},"q":{"type":"string"}},"required":["id","q"],"type":"object"}}}],"stream":true,"stream_options":{"include_usage":true}}"#;

const GOLDEN_ANTHROPIC: &[u8] = br#"{"model":"fixture-model","max_tokens":1024,"system":"System instruction.","messages":[{"role":"user","content":"Inspect item."},{"role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"lookup","input":{"id":9007199254740993,"q":"rust"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"result-1"}]}],"tools":[{"name":"lookup","description":"Look up an item","input_schema":{"properties":{"id":{"type":"integer"},"q":{"type":"string"}},"required":["id","q"],"type":"object"}}],"stream":true}"#;

const GOLDEN_GEMINI: &[u8] = br#"{"contents":[{"parts":[{"text":"Inspect item."}],"role":"user"},{"parts":[{"functionCall":{"args":{"id":9007199254740993,"q":"rust"},"name":"lookup"}}],"role":"model"},{"parts":[{"functionResponse":{"name":"lookup","response":{"content":"result-1"}}}],"role":"user"}],"generationConfig":{"maxOutputTokens":1024},"systemInstruction":{"parts":[{"text":"System instruction."}]},"tools":[{"functionDeclarations":[{"description":"Look up an item","name":"lookup","parameters":{"properties":{"id":{"type":"integer"},"q":{"type":"string"}},"required":["id","q"],"type":"object"}}]}]}"#;

fn sample_request(session_id: &str) -> ChatRequest {
    ChatRequest {
        model: "fixture-model".into(),
        messages: vec![
            Message {
                role: "system".into(),
                content: "System instruction.".into(),
                tool_calls: Vec::new(),
                tool_call_id: String::new(),
                tool_name: String::new(),
            },
            Message {
                role: "user".into(),
                content: "Inspect item.".into(),
                tool_calls: Vec::new(),
                tool_call_id: String::new(),
                tool_name: String::new(),
            },
            Message {
                role: "assistant".into(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "lookup".into(),
                    arguments: r#"{"id":9007199254740993,"q":"rust"}"#.into(),
                }],
                tool_call_id: String::new(),
                tool_name: String::new(),
            },
            Message {
                role: "tool".into(),
                content: "result-1".into(),
                tool_calls: Vec::new(),
                tool_call_id: "call_1".into(),
                tool_name: "lookup".into(),
            },
        ],
        tools: vec![ToolDef {
            name: "lookup".into(),
            description: "Look up an item".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "q": {"type": "string"}
                },
                "required": ["id", "q"]
            }),
        }],
        max_tokens: 1024,
        session_id: session_id.into(),
    }
}

fn header_values<'a>(request: &'a Recorded, name: &str) -> Vec<&'a [u8]> {
    request
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_slice())
        .collect()
}

async fn drain(provider: &dyn Provider, request: &ChatRequest) {
    let (_tx, cancel) = watch::channel(false);
    let mut events = provider.chat_stream(request, cancel).await.unwrap();
    while events.recv().await.is_some() {}
}

#[tokio::test]
async fn all_four_llm_providers_match_golden_bytes_and_session_header_rules() {
    let with_session = sample_request("sess-fixed");
    let without_session = sample_request("");
    let sse_ok = || Reply::Sse {
        chunks: vec!["data: [DONE]\n\n".into()],
        delay_ms: 0,
    };

    // 1. OpenAI (with session + without session across fresh instances)
    let openai_body = {
        let server = MockHttp::start(vec![sse_ok(), sse_ok()]);
        let url = Url::parse(&format!("http://{}/v1/chat/completions", server.addr)).unwrap();
        for req in [&with_session, &without_session] {
            let client = TransportClient::new(HeaderMap::new(), false).unwrap();
            let provider = OpenAiProvider::with_options(
                "key".into(),
                url.clone(),
                client,
                Duration::from_secs(5),
            )
            .unwrap();
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, GOLDEN_OPENAI);
        assert_eq!(requests[1].raw_body, GOLDEN_OPENAI);
        assert_eq!(
            header_values(&requests[0], "x-opencode-session"),
            [b"sess-fixed".as_slice()]
        );
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
        requests[0].raw_body.clone()
    };

    // 2. Compatible (must match OpenAI wire byte-for-byte in both session states)
    {
        let server = MockHttp::start(vec![sse_ok(), sse_ok()]);
        let url = Url::parse(&format!(
            "http://{}/inference/go/openai/v1/chat/completions",
            server.addr
        ))
        .unwrap();
        for req in [&with_session, &without_session] {
            let client = TransportClient::new(HeaderMap::new(), false).unwrap();
            let inner = OpenAiProvider::with_options(
                "key".into(),
                url.clone(),
                client,
                Duration::from_secs(5),
            )
            .unwrap();
            let provider = CompatibleProvider::new("opencode".into(), inner);
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, openai_body);
        assert_eq!(requests[1].raw_body, openai_body);
        assert_eq!(
            header_values(&requests[0], "x-opencode-session"),
            [b"sess-fixed".as_slice()]
        );
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
    }

    // 3. Anthropic (ignores session_id and matches golden bytes)
    {
        let anthropic_ok = || Reply::Sse {
            chunks: vec![r#"data: {"type":"message_stop"}"#.to_owned() + "\n\n"],
            delay_ms: 0,
        };
        let server = MockHttp::start(vec![anthropic_ok(), anthropic_ok()]);
        let base = format!("http://{}", server.addr);
        for req in [&with_session, &without_session] {
            let provider = AnthropicProvider::new(&base, "key", false).unwrap();
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, GOLDEN_ANTHROPIC);
        assert_eq!(requests[1].raw_body, GOLDEN_ANTHROPIC);
        assert!(header_values(&requests[0], "x-opencode-session").is_empty());
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
    }

    // 4. Gemini (ignores session_id and matches golden bytes)
    {
        let gemini_ok = || Reply::Sse {
            chunks: vec![r#"data: {"candidates":[{"finishReason":"STOP"}]}"#.to_owned() + "\n\n"],
            delay_ms: 0,
        };
        let server = MockHttp::start(vec![gemini_ok(), gemini_ok()]);
        let base = format!("http://{}", server.addr);
        for req in [&with_session, &without_session] {
            let provider = GeminiProvider::new(&base, "key", false).unwrap();
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, GOLDEN_GEMINI);
        assert_eq!(requests[1].raw_body, GOLDEN_GEMINI);
        assert!(header_values(&requests[0], "x-opencode-session").is_empty());
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
    }
}
```

- [x] **步骤 3　运行验证**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-deepseek --locked --test wire_determinism
cargo test -p arbitrate-llm --locked --test wire_determinism
git diff --check
```

预期全部通过，零 Clippy 警告。

- [x] **步骤 4　提交**

```sh
git add -- crates/arbitrate-deepseek/tests/wire_determinism.rs crates/arbitrate-llm/tests/wire_determinism.rs
git commit -m "test(providers): 补充跨 provider 请求序列化确定性回归"
```

---

### Task 4：新增手动双门控在线冒烟测试入口（`#[ignore]`，永不进 CI）

**文件**
- 创建：`crates/arbitrate-deepseek/tests/smoke_manual.rs`
- 创建：`crates/arbitrate-llm/tests/opencode_smoke_manual.rs`

**接口契约**
- 消费：
  - `arbitrate_deepseek::{Client, Error, FILE_PURPOSE_TEXT_RECOGNITION, FileUploadRequest, StreamEvent, TTS_AUDIO_WAV, TTS_VOICE_STELLA, TtsRequest, wire::{ChatRequest, MODEL_V41_FLASH}}` 与 `arbitrate_core::types::Message`
  - `arbitrate_llm::{ChatRequest, CompatibleProvider, Event, Message, OpenAiProvider, Provider, ProviderError, opencatalog::{self, CatalogError, Snapshot}, transport::{DEFAULT_REQUEST_TIMEOUT, TransportClient}}` 与 `arbitrate_core::pricing::{MODEL_OPENCODE_V41_FLASH, OPENCODE_GO_MODELS}`
- 安全与门控约束：
  1. 双门控精确要求 `SEEK_SMOKE == "1"`（不做前后空白裁剪）且对应凭据环境变量（`DEEPSEEK_API_KEY` 或 `OPENCODE_API_KEY`）经 `trim()` 后非空。
  2. 常规 `cargo test --workspace --locked` **绝不发起任何外部网络请求**，仅运行门控单测、模型选择/release UA 守卫单测与合成凭据脱敏失败回归。
  3. 失败摘要函数仅输出固定类别文案与 HTTP 状态码（如 `api status 401`、`exhausted after 2 attempts: api status 503`、`stream_error`、`decode_error`），**绝不**打印 `Error`/`ProviderError` 的 `Debug`、服务端原始响应正文、原始 `finish_reason` 详情或凭据。
  4. DeepSeek 冒烟必须校验真实有效输出：Chat 断言非空正文，ChatStream 断言非空流式正文且正常结束原因（非空且非哨兵），Files 断言非空上传 ID 且 `bytes > 0`，TTS 断言返回合法 `RIFF/WAVE` 头部，ASR 断言 `duration_ms > 0` 且转写文本非空。
  5. OpenCode 资格冒烟必须在首个 HTTP 请求前检查 `--release` 构建（确保发送 `arbitrate/<version>` 而非 `arbitrate/dev`）；使用正式 Chat Completions 路由 `https://opencode.ai/inference/go/openai/v1/chat/completions`；仅从目录返回的 Chat Completions 模型中选取确认的**非免费**模型（若传入 `OPENCODE_SMOKE_MODEL`，也必须存在于目录中且 `!free`）；断言非空文本输出与正数 token 用量；日志只打印受控字段（禁止原样输出远端或环境变量模型名）。手动执行时先安全设置凭据环境变量，再运行仅显式传 `SEEK_SMOKE=1` 的 `--release` 命令；未运行、请求失败或缺少网关计费来源证据时，资格保持「未验证」。

- [x] **步骤 1　创建 `crates/arbitrate-deepseek/tests/smoke_manual.rs`**

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::future;
use std::time::Duration;

use arbitrate_core::types::Message;
use arbitrate_deepseek::wire::{ChatRequest, MODEL_V41_FLASH};
use arbitrate_deepseek::{
    Client, Error, FILE_PURPOSE_TEXT_RECOGNITION, FileUploadRequest, StreamEvent, TTS_AUDIO_WAV,
    TTS_VOICE_STELLA, TtsRequest,
};
use mock_http::{MockHttp, Reply};
use tokio::sync::watch;

fn smoke_gate(flag: Option<&str>, key: Option<&str>) -> Option<String> {
    if flag != Some("1") {
        return None;
    }
    key.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn summarize_error(error: &Error) -> String {
    match error {
        Error::MissingApiKey => "missing_api_key".into(),
        Error::RequestConfig(_) => "request_config".into(),
        Error::Encode(_) => "encode".into(),
        Error::Transport(err) if err.is_timeout() => "transport timeout".into(),
        Error::Transport(_) => "transport".into(),
        Error::Api(api) => format!("api status {}", api.status),
        Error::Decode(_) => "decode".into(),
        Error::EmptyAudio => "empty_audio".into(),
        Error::Cancelled => "cancelled".into(),
        Error::Exhausted { attempts, source } => {
            format!(
                "exhausted after {attempts} attempts: {}",
                summarize_error(source)
            )
        }
    }
}

fn check_finish_reason(finish_reason: &str) -> Result<(), &'static str> {
    if finish_reason.starts_with("stream_error:") {
        return Err("stream_error");
    }
    if finish_reason.starts_with("decode_error:") {
        return Err("decode_error");
    }
    Ok(())
}

#[test]
fn deepseek_smoke_requires_exact_flag_and_non_empty_api_key() {
    assert_eq!(smoke_gate(None, None), None);
    assert_eq!(smoke_gate(Some("1"), None), None);
    assert_eq!(smoke_gate(Some("1"), Some("   ")), None);
    assert_eq!(smoke_gate(Some(" 1 "), Some("fixture-key")), None);
    assert_eq!(smoke_gate(Some("true"), Some("fixture-key")), None);
    assert_eq!(smoke_gate(Some("0"), Some("fixture-key")), None);
    assert_eq!(
        smoke_gate(Some("1"), Some(" fixture-key ")).as_deref(),
        Some("fixture-key")
    );
}

#[tokio::test]
async fn deepseek_smoke_failure_summaries_never_leak_reflected_credentials() {
    let secret = "synthetic-live-secret";
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 401,
            body: format!(r#"{{"error":{{"message":"invalid key {secret}"}}}}"#),
        },
        Reply::Json {
            status: 200,
            body: format!(r#"{{"choices":[{{"index":"{secret}"}}]}}"#),
        },
        Reply::Json {
            status: 200,
            body: format!(r#"{{"choices":[{{"index":"{secret}"}}]}}"#),
        },
        Reply::Sse {
            chunks: Vec::new(),
            delay_ms: 0,
        },
        Reply::Json {
            status: 403,
            body: format!("denied for {secret}"),
        },
    ]);
    let client = Client::with_options(
        secret.into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|_| future::ready(()));
    let request = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: vec![Message {
            role: "user".into(),
            content: "ping".into(),
            ..Message::default()
        }],
        ..ChatRequest::default()
    };

    let (_tx, mut cancel) = watch::channel(false);
    let api_summary = summarize_error(&client.chat(&request, &mut cancel).await.unwrap_err());
    assert_eq!(api_summary, "api status 401");
    assert!(!api_summary.contains(secret));

    let decode_summary = summarize_error(&client.chat(&request, &mut cancel).await.unwrap_err());
    assert_eq!(decode_summary, "exhausted after 2 attempts: decode");
    assert!(!decode_summary.contains(secret));

    let (_stream_tx, stream_cancel) = watch::channel(false);
    let mut stream = client.chat_stream(&request, stream_cancel).await.unwrap();
    let mut sentinel = None;
    while let Some(event) = stream.recv().await {
        if let StreamEvent::Done { finish_reason, .. } = event {
            sentinel = Some(check_finish_reason(&finish_reason).unwrap_err());
        }
    }
    let sentinel = sentinel.expect("reopen failure must emit sentinel Done");
    assert_eq!(sentinel, "stream_error");
    assert!(!sentinel.contains(secret));
}

#[tokio::test]
#[ignore = "手动在线冒烟，永不进 CI；需显式设置 SEEK_SMOKE=1 与 DEEPSEEK_API_KEY 后使用 --ignored 运行"]
async fn manual_deepseek_chat_and_stream_smoke() {
    let key = smoke_gate(
        std::env::var("SEEK_SMOKE").ok().as_deref(),
        std::env::var("DEEPSEEK_API_KEY").ok().as_deref(),
    )
    .expect("manual smoke requires SEEK_SMOKE=1 and non-empty DEEPSEEK_API_KEY");

    let client = Client::new(key).unwrap_or_else(|err| {
        panic!(
            "construct DeepSeek client failed: {}",
            summarize_error(&err)
        )
    });
    let request = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: vec![Message {
            role: "user".into(),
            content: "Reply with a single word: ok".into(),
            ..Message::default()
        }],
        max_tokens: 16,
        ..ChatRequest::default()
    };

    let (_tx, mut cancel) = watch::channel(false);
    let response = client
        .chat(&request, &mut cancel)
        .await
        .unwrap_or_else(|err| panic!("live DeepSeek chat failed: {}", summarize_error(&err)));
    assert!(
        !response.choices.is_empty(),
        "live chat response had no choices"
    );
    assert!(
        !response.choices[0].message.content.trim().is_empty(),
        "live chat response returned empty content"
    );
    eprintln!(
        "deepseek_chat_smoke: status=ok content_bytes={}",
        response.choices[0].message.content.len(),
    );

    let (_stream_tx, stream_cancel) = watch::channel(false);
    let mut stream = client
        .chat_stream(&request, stream_cancel)
        .await
        .unwrap_or_else(|err| {
            panic!(
                "live DeepSeek chat_stream open failed: {}",
                summarize_error(&err)
            )
        });
    let mut stream_text = String::new();
    let mut finish = None;
    while let Some(event) = stream.recv().await {
        match event {
            StreamEvent::Delta(delta) => stream_text.push_str(&delta),
            StreamEvent::Done { finish_reason, .. } => {
                check_finish_reason(&finish_reason)
                    .unwrap_or_else(|kind| panic!("live DeepSeek stream failed: {kind}"));
                finish = Some(finish_reason);
            }
            StreamEvent::ReasoningDelta(_) | StreamEvent::ToolCallDelta(_) => {}
        }
    }
    let finish = finish.expect("live DeepSeek stream closed without Done event");
    assert!(
        !finish.trim().is_empty(),
        "live DeepSeek stream ended with empty finish_reason"
    );
    assert!(
        !stream_text.trim().is_empty(),
        "live DeepSeek stream returned empty text"
    );
    eprintln!(
        "deepseek_stream_smoke: status=ok stream_bytes={} finish_present=true",
        stream_text.len(),
    );
}

#[tokio::test]
#[ignore = "手动 DeepSeek 工具端点（Files/ASR/TTS）在线冒烟，永不进 CI；需 SEEK_SMOKE=1 与 DEEPSEEK_API_KEY"]
async fn manual_deepseek_files_asr_tts_smoke() {
    let key = smoke_gate(
        std::env::var("SEEK_SMOKE").ok().as_deref(),
        std::env::var("DEEPSEEK_API_KEY").ok().as_deref(),
    )
    .expect("manual tool smoke requires SEEK_SMOKE=1 and non-empty DEEPSEEK_API_KEY");

    let client = Client::new(key).unwrap_or_else(|err| {
        panic!(
            "construct DeepSeek client failed: {}",
            summarize_error(&err)
        )
    });
    let (_tx, mut cancel) = watch::channel(false);

    // 1. Files upload
    let file = client
        .upload_file(
            &FileUploadRequest {
                filename: "smoke.txt".into(),
                data: b"arbitrate m1.4 manual smoke\n".to_vec(),
                purpose: FILE_PURPOSE_TEXT_RECOGNITION.into(),
            },
            &mut cancel,
        )
        .await
        .unwrap_or_else(|err| {
            panic!(
                "live DeepSeek upload_file failed: {}",
                summarize_error(&err)
            )
        });
    assert!(!file.id.is_empty(), "live upload_file returned empty id");
    assert!(file.bytes > 0, "live upload_file returned zero bytes");
    eprintln!(
        "deepseek_files_smoke: status=ok file_id_len={} file_bytes={} file_pages={}",
        file.id.len(),
        file.bytes,
        file.page_count,
    );

    // 2. TTS synthesis -> 3. ASR round-trip on the synthesized WAV audio
    let audio = client
        .tts(
            &TtsRequest {
                text: "ok".into(),
                voice_id: TTS_VOICE_STELLA.into(),
                format: TTS_AUDIO_WAV.into(),
            },
            &mut cancel,
        )
        .await
        .unwrap_or_else(|err| panic!("live DeepSeek tts failed: {}", summarize_error(&err)));
    assert!(
        audio.len() >= 12 && &audio[..4] == b"RIFF" && &audio[8..12] == b"WAVE",
        "live tts did not return a valid RIFF/WAVE header"
    );
    eprintln!(
        "deepseek_tts_smoke: status=ok format=riff_wave wav_bytes={}",
        audio.len(),
    );

    let transcript = client
        .asr(&audio, &mut cancel)
        .await
        .unwrap_or_else(|err| panic!("live DeepSeek asr failed: {}", summarize_error(&err)));
    assert!(
        transcript.duration_ms > 0,
        "live asr returned non-positive duration"
    );
    assert!(
        !transcript.text.trim().is_empty(),
        "live asr returned empty transcript"
    );
    eprintln!(
        "deepseek_asr_smoke: status=ok duration_ms={} text_bytes={}",
        transcript.duration_ms,
        transcript.text.len(),
    );
}
```

- [x] **步骤 2　创建 `crates/arbitrate-llm/tests/opencode_smoke_manual.rs`**

```rust
use arbitrate_core::pricing::{MODEL_OPENCODE_V41_FLASH, OPENCODE_GO_MODELS};
use arbitrate_llm::opencatalog::{self, CatalogError, Model, Snapshot};
use arbitrate_llm::transport::{DEFAULT_REQUEST_TIMEOUT, TransportClient};
use arbitrate_llm::{
    ChatRequest, CompatibleProvider, Event, Message, OpenAiProvider, Provider, ProviderError,
    TurnDone,
};
use reqwest::{Url, header::HeaderMap};
use tokio::sync::watch;

const OPENCODE_CHAT_ENDPOINT: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";

fn opencode_smoke_gate(flag: Option<&str>, key: Option<&str>) -> Option<String> {
    if flag != Some("1") {
        return None;
    }
    key.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn require_release_ua(is_debug: bool) -> Result<&'static str, &'static str> {
    if is_debug {
        Err("OpenCode UA eligibility smoke must run with --release to send arbitrate/<version>")
    } else {
        Ok(concat!("arbitrate/", env!("CARGO_PKG_VERSION")))
    }
}

fn select_paid_chat_model(snapshot: &Snapshot, explicit: Option<&str>) -> Option<String> {
    if let Some(requested) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return snapshot
            .models
            .iter()
            .find(|model| model.id == requested && !model.free)
            .map(|model| model.id.clone());
    }
    if snapshot
        .models
        .iter()
        .any(|model| model.id == MODEL_OPENCODE_V41_FLASH && !model.free)
    {
        return Some(MODEL_OPENCODE_V41_FLASH.to_owned());
    }
    snapshot
        .models
        .iter()
        .find(|model| !model.free)
        .map(|model| model.id.clone())
}

fn format_catalog_report(ua: &str, model_in_builtin_table: bool, catalog_models: usize) -> String {
    format!(
        "opencode_catalog_smoke: status=ok ua={ua} model_in_builtin_table={model_in_builtin_table} model_free=false catalog_models={catalog_models}",
    )
}

fn format_chat_report(ua: &str, text_bytes: usize, done: &TurnDone) -> String {
    format!(
        "opencode_chat_smoke: status=ok ua={ua} endpoint={OPENCODE_CHAT_ENDPOINT} text_bytes={text_bytes} input_tokens={} output_tokens={} cached_input_tokens={}",
        done.input_tokens, done.output_tokens, done.cached_input_tokens,
    )
}

fn summarize_catalog_error(error: &CatalogError) -> String {
    match error {
        CatalogError::MissingKey => "missing_key".into(),
        CatalogError::RequestConfig => "request_config".into(),
        CatalogError::Transport(err) if err.is_timeout() => "transport timeout".into(),
        CatalogError::Transport(_) => "transport".into(),
        CatalogError::HttpStatus { status, .. } => format!("http status {status}"),
        CatalogError::BodyTooLarge => "body_too_large".into(),
        CatalogError::Decode { category, .. } => format!("decode {category:?}"),
        CatalogError::NoUsableModels => "no_usable_models".into(),
        CatalogError::BackgroundTask(_) => "background_task".into(),
    }
}

fn summarize_provider_error(error: &ProviderError) -> String {
    match error {
        ProviderError::RequestConfig(_) => "request_config".into(),
        ProviderError::Encode(_) => "encode".into(),
        ProviderError::Transport(err) if err.is_timeout() => "transport timeout".into(),
        ProviderError::Transport(_) => "transport".into(),
        ProviderError::HttpStatus { status } => format!("http status {status}"),
        ProviderError::Decode(_) => "decode".into(),
        ProviderError::InvalidStream(reason) => format!("invalid_stream {reason}"),
        ProviderError::Cancelled => "cancelled".into(),
    }
}

#[test]
fn opencode_smoke_enforces_release_ua_paid_catalog_model_and_controlled_logs() {
    assert_eq!(opencode_smoke_gate(None, None), None);
    assert_eq!(opencode_smoke_gate(Some("1"), None), None);
    assert_eq!(opencode_smoke_gate(Some("1"), Some(" ")), None);
    assert_eq!(opencode_smoke_gate(Some(" 1 "), Some("fixture-key")), None);
    assert_eq!(opencode_smoke_gate(Some("yes"), Some("fixture-key")), None);
    assert_eq!(
        opencode_smoke_gate(Some("1"), Some(" fixture-key ")).as_deref(),
        Some("fixture-key")
    );

    assert!(require_release_ua(true).is_err());
    assert_eq!(
        require_release_ua(false),
        Ok(concat!("arbitrate/", env!("CARGO_PKG_VERSION")))
    );

    let model = |id: &str, free: bool| Model {
        id: id.into(),
        label: id.into(),
        context: 128_000,
        input_per_mtok: if free { 0.0 } else { 1.0 },
        hit_per_mtok: 0.0,
        output_per_mtok: if free { 0.0 } else { 2.0 },
        free,
    };
    let snapshot = Snapshot {
        fetched_at: Some(100),
        models: vec![
            model("demo-free", true),
            model("paid-model", false),
            model(MODEL_OPENCODE_V41_FLASH, false),
        ],
    };
    assert_eq!(
        select_paid_chat_model(&snapshot, None).as_deref(),
        Some(MODEL_OPENCODE_V41_FLASH)
    );
    assert_eq!(
        select_paid_chat_model(&snapshot, Some(" paid-model ")).as_deref(),
        Some("paid-model")
    );
    assert_eq!(select_paid_chat_model(&snapshot, Some("demo-free")), None);
    assert_eq!(select_paid_chat_model(&snapshot, Some("not-in-cat")), None);

    let only_free = Snapshot {
        fetched_at: Some(100),
        models: vec![model("demo-free", true)],
    };
    assert_eq!(select_paid_chat_model(&only_free, None), None);

    let fallback = Snapshot {
        fetched_at: Some(100),
        models: vec![model("demo-free", true), model("paid-model", false)],
    };
    assert_eq!(
        select_paid_chat_model(&fallback, None).as_deref(),
        Some("paid-model")
    );

    let untrusted = "untrusted-remote-model\nsecret";
    let catalog_report = format_catalog_report("arbitrate/0.1.0", false, 3);
    let chat_report = format_chat_report(
        "arbitrate/0.1.0",
        2,
        &TurnDone {
            finish_reason: "stop".into(),
            input_tokens: 10,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
    );
    assert!(!catalog_report.contains(untrusted));
    assert!(!chat_report.contains(untrusted));
    assert!(catalog_report.contains("model_free=false"));
    assert!(chat_report.contains("input_tokens=10"));

    let secret = "synthetic-opencode-secret";
    let status_summary = summarize_catalog_error(&CatalogError::HttpStatus {
        status: 403,
        body_prefix: format!("denied {secret}"),
    });
    assert_eq!(status_summary, "http status 403");
    assert!(!status_summary.contains(secret));
}

#[tokio::test]
#[ignore = "手动 OpenCode 在线资格验证，永不进 CI；必须使用 --release 并设 SEEK_SMOKE=1 与 OPENCODE_API_KEY 运行"]
async fn manual_opencode_catalog_and_ua_eligibility_smoke() {
    let ua = require_release_ua(cfg!(debug_assertions)).unwrap_or_else(|reason| panic!("{reason}"));
    let key = opencode_smoke_gate(
        std::env::var("SEEK_SMOKE").ok().as_deref(),
        std::env::var("OPENCODE_API_KEY").ok().as_deref(),
    )
    .expect("manual OpenCode smoke requires SEEK_SMOKE=1 and non-empty OPENCODE_API_KEY");

    let catalog_client = opencatalog::default_client(true).unwrap_or_else(|err| {
        panic!(
            "build catalog client failed: {}",
            summarize_catalog_error(&err)
        )
    });
    let snapshot = catalog_client.fetch(&key).await.unwrap_or_else(|err| {
        panic!(
            "live OpenCode catalogue fetch failed: {}",
            summarize_catalog_error(&err)
        )
    });
    let model = select_paid_chat_model(
        &snapshot,
        std::env::var("OPENCODE_SMOKE_MODEL").ok().as_deref(),
    )
    .expect("live OpenCode catalogue has no matching non-free chat-completions model");
    let model_in_builtin_table = OPENCODE_GO_MODELS.iter().any(|row| row.id == model);
    eprintln!(
        "{}",
        format_catalog_report(ua, model_in_builtin_table, snapshot.models.len())
    );

    let endpoint = Url::parse(OPENCODE_CHAT_ENDPOINT).expect("parse OpenCode chat endpoint");
    let transport = TransportClient::new(HeaderMap::new(), true)
        .unwrap_or_else(|err| panic!("build transport failed: {}", err.without_url()));
    let inner = OpenAiProvider::with_options(key, endpoint, transport, DEFAULT_REQUEST_TIMEOUT)
        .unwrap_or_else(|err| {
            panic!(
                "build OpenAI provider failed: {}",
                summarize_provider_error(&err)
            )
        });
    let provider = CompatibleProvider::new("opencode".into(), inner);

    let request = ChatRequest {
        model,
        messages: vec![Message {
            role: "user".into(),
            content: "Reply with a single word: ok".into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
            tool_name: String::new(),
        }],
        tools: Vec::new(),
        max_tokens: 16,
        session_id: "arbitrate-m14-manual-smoke".into(),
    };
    let (_tx, cancel) = watch::channel(false);
    let mut events = provider
        .chat_stream(&request, cancel)
        .await
        .unwrap_or_else(|err| {
            panic!(
                "live OpenCode chat_stream open failed: {}",
                summarize_provider_error(&err)
            )
        });

    let mut text = String::new();
    let mut done = None;
    while let Some(event) = events.recv().await {
        match event {
            Event::ErrorEvent(err) => {
                panic!(
                    "live OpenCode stream failed: {}",
                    summarize_provider_error(&err)
                )
            }
            Event::TextDelta(delta) => text.push_str(&delta),
            Event::TurnDone(turn) => done = Some(turn),
            Event::ToolCallDone(_) => {}
        }
    }
    let done = done.expect("live OpenCode stream closed without TurnDone");
    assert!(
        !text.trim().is_empty(),
        "live OpenCode stream returned empty text"
    );
    assert!(
        done.input_tokens > 0 || done.output_tokens > 0,
        "live OpenCode stream reported zero token usage"
    );
    eprintln!("{}", format_chat_report(ua, text.len(), &done));
}
```

手动运行标准命令（先交互式安全设置凭据环境变量，避免 shell 重定向或命令历史留痕，再仅显式传入 `SEEK_SMOKE=1`；OpenCode 必须带 `--release` 并核对控制台账单来源后才能登记计费资格「已验证」）：

```sh
# DeepSeek 真实端点冒烟（需真实 DEEPSEEK_API_KEY）
read -rs DEEPSEEK_API_KEY && export DEEPSEEK_API_KEY
SEEK_SMOKE=1 cargo test -p arbitrate-deepseek --locked --test smoke_manual -- --ignored --nocapture

# OpenCode 目录与产品 UA 资格验证（需真实 OPENCODE_API_KEY，必须 --release）
read -rs OPENCODE_API_KEY && export OPENCODE_API_KEY
SEEK_SMOKE=1 cargo test -p arbitrate-llm --release --locked --test opencode_smoke_manual -- --ignored --nocapture
```

- [x] **步骤 3　运行验证**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-deepseek --locked --test smoke_manual
cargo test -p arbitrate-llm --locked --test opencode_smoke_manual
git diff --check
```

预期 `smoke_manual` 为 2 passed、0 failed、2 ignored；`opencode_smoke_manual` 为 1 passed、0 failed、1 ignored；且完全不访问外网。

- [x] **步骤 4　提交**

```sh
git add -- crates/arbitrate-deepseek/tests/smoke_manual.rs crates/arbitrate-llm/tests/opencode_smoke_manual.rs
git commit -m "test(providers): 添加手动双门控在线冒烟测试入口"
```

---

### Task 5：M1.4 全量门禁、三平台原生 CI、签收归档与父级文档回写

**文件**
- 仓库内：`docs/m1-provider-contract.md`、`docs/deferred.md`、`docs/superpowers/plans/2026-12-02-m1-plan9-stage-acceptance.md`、`docs/archive/m1-stage-acceptance/README.md`、`docs/archive/m1-stage-acceptance/2026-12-02-m1-plan9-stage-acceptance.md`
- 仓库外父级工作区文档（不纳入 `arbitrate-rs` Git 提交，合并后单独同步并记录）：`../plans/m1-providers.md`、`../plans/m0-scaffold-core.md`、`../seek-rust-rewrite-plan.md`

- [x] **步骤 1　冻结实现 SHA 并运行本地全量门禁**

```sh
set -e
BASE=bef97c72aec2da6f07547eebeed37a4ee5899f11
FEATURE_BRANCH=feat/m1-stage-acceptance
PLAN_PATH=docs/superpowers/plans/2026-12-02-m1-plan9-stage-acceptance.md
test "$(git branch --show-current)" = "$FEATURE_BRANCH"
git diff --quiet
git diff --cached --quiet
test -z "$(git ls-files --others --exclude-standard -- . ":(exclude,top)$PLAN_PATH")"
IMPLEMENTATION_SHA=$(git rev-parse HEAD)
git merge-base --is-ancestor "$BASE" "$IMPLEMENTATION_SHA"
git diff --check "$BASE" "$IMPLEMENTATION_SHA"
git diff --exit-code "$BASE" "$IMPLEMENTATION_SHA" -- Cargo.lock assets ':(glob)**/Cargo.toml' crates/arbitrate-core
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo test --workspace --locked
cargo test -p arbitrate-llm --release --locked --test http_fixture --test opencatalog_fetch
rustc -vV
printf 'IMPLEMENTATION_SHA=%s\n' "$IMPLEMENTATION_SHA"
```

记录实际 Rust 版本、目标平台、通过/失败/忽略统计（预期：488 passed、0 failed、5 ignored——原有 2 个显式 fixture/Han 生成器 + Task 4 新增 3 个手动双门控在线冒烟）以及 `--release` 构建 UA（`arbitrate/0.1.0`）验证结果。

- [x] **步骤 2　推送冻结 SHA 并等待三平台原生 CI 全部通过**

```sh
git push origin "$IMPLEMENTATION_SHA:refs/heads/$FEATURE_BRANCH"
gh run list --repo bluetoblack9/JueHArbitrate --workflow ci.yml --event push --commit "$IMPLEMENTATION_SHA" --json databaseId,headSha,status,conclusion,url --jq '.[] | {databaseId,headSha,status,conclusion,url}'
```

记录 `RUN_ID` 后执行：

```sh
gh run watch "$RUN_ID" --repo bluetoblack9/JueHArbitrate --exit-status
gh run view "$RUN_ID" --repo bluetoblack9/JueHArbitrate --json headSha,jobs --jq '{headSha,jobs:[.jobs[] | {name,status,conclusion,url,steps:[.steps[] | {name,conclusion}]}]}'
```

确认同一 `IMPLEMENTATION_SHA` 的 Linux（含 `cargo-deny` 与 `musl`）、macOS、Windows（含 `Windows build`）全部为 `completed / success` 后再进入文档归档。

- [x] **步骤 3　在功能分支归档实现 SHA 与三平台 CI（PR 待创建）**

1. 在 `docs/m1-provider-contract.md` 追加 `## M1.4 阶段验收与签收`，登记：
   - M1.0–M1.4 全批次验收表（M1.0–M1.3 记录各自已合并 PR 与三平台 CI；M1.4 记录冻结 `IMPLEMENTATION_SHA`、三平台 CI 链接，并标明本批「PR 待创建」）；
   - 逐条对照 `plans/m1-providers.md` §2 M1.4 **16 项**验收判据的证据映射表（每条列出实际测试文件、用例与验证命令）；
   - M1 行为偏差评审总表（覆盖 `plans/m1-providers.md` §4 全部条目及 M1.1–M1.3 实施强化偏差）；
   - 手工在线门控分项证据表（以下 8 项分别登记状态「通过 / 失败 / 未运行（未验证）」与实测证据，避免混记）：
     1. `DeepSeek Chat`：非空 choices 与有效正文长度（`deepseek_chat_smoke`）；
     2. `DeepSeek ChatStream`：非空流式正文、正常 `finish_reason`、无哨兵错误（`deepseek_stream_smoke`）；
     3. `DeepSeek Files`：上传文件 ID 存在、`bytes > 0` 与页数（`deepseek_files_smoke`）；
     4. `DeepSeek TTS`：返回有效 `RIFF/WAVE` 头部与 WAV 字节数（`deepseek_tts_smoke`）；
     5. `DeepSeek ASR`：正数 `duration_ms` 与非空转写结果（`deepseek_asr_smoke`）；
     6. `OpenCode 目录连通`：`--release` `arbitrate/0.1.0` UA、目录可用模型数与已确认的非免费模型来源（`opencode_catalog_smoke`）；
     7. `OpenCode 聊天用量`：正式 `/inference/go/openai/v1/chat/completions` 非空有效文本与正数 token 用量（`opencode_chat_smoke`）；
     8. `OpenCode 网关计费资格`：独立于目录与聊天连通，需匹配 OpenCode 控制台账单/计费来源确认 Go allowance 计费识别；未运行、失败或缺少计费来源证据时必须保持「未验证」并注明后续归属；
   - 供 M2 消费的冻结接口清单。
2. 在 `docs/deferred.md` 追加 `# 延后登记（M1.4 末）`，关闭已完成并验证的 M1 遗留项（`opencatalog` 库与覆盖表接线准备、`tts_billable_chars`、`core Cargo.toml` 尾换行与冗余 `serde_json` dev-dep），明确移交 M2/M3/M4/M5 的接线清单与上述 8 项手工在线门控状态。
3. 创建 `docs/archive/m1-stage-acceptance/README.md`（参照 `docs/archive/m0-plan4/README.md` 结构汇总 M1 全阶段交付、提交链、三平台 CI 与分项手工门控状态，本批 PR 标明待创建），勾选本计划已完成的步骤（保留步骤 4、5 未勾选）并追加 `## 验收记录`，复制逐字节一致的快照至 `docs/archive/m1-stage-acceptance/2026-12-02-m1-plan9-stage-acceptance.md`。

```sh
test "$(git rev-parse HEAD)" = "$IMPLEMENTATION_SHA"
ARCHIVE_PATH=docs/archive/m1-stage-acceptance/2026-12-02-m1-plan9-stage-acceptance.md
mkdir -p docs/archive/m1-stage-acceptance
cp "$PLAN_PATH" "$ARCHIVE_PATH"
cmp "$PLAN_PATH" "$ARCHIVE_PATH"
git add -- docs/m1-provider-contract.md docs/deferred.md "$PLAN_PATH" "$ARCHIVE_PATH" docs/archive/m1-stage-acceptance/README.md
git diff --cached --check
git commit -m "docs(m1): 归档 M1.4 阶段验收与三平台 CI 证据"
ARCHIVE_SHA=$(git rev-parse HEAD)
printf 'IMPLEMENTATION_SHA=%s\nARCHIVE_SHA=%s\n' "$IMPLEMENTATION_SHA" "$ARCHIVE_SHA"
git push -u origin "$FEATURE_BRANCH"
```

- [ ] **步骤 4　发起 PR 并以 merge commit 合并**

向 `main` 发起 PR（标题 `chore(m1): M1.4 阶段验收与签收`），正文包含 `IMPLEMENTATION_SHA`、可点击的归档链接、M1.0–M1.4 汇总与三平台 CI 链接。等待 PR head 全部检查及评审通过后，经人工确认后在 GitHub 使用 **merge commit** 合并至 `main`（保留 `IMPLEMENTATION_SHA` 与 `ARCHIVE_SHA`）。记录最终 PR 编号 `PR_NUM` 与合并提交 `MERGE_SHA`。

- [ ] **步骤 5　合并后硬门禁同步/删分支、补记仓库内最终 PR/合并 SHA 及回写仓库外父级文档**

1. 切回本地 `main` 并快进同步。新开 shell 时先从已合入的 `docs/archive/m1-stage-acceptance/README.md` 或 PR 历史手动导出 `IMPLEMENTATION_SHA` 与 `ARCHIVE_SHA`（例如 `export IMPLEMENTATION_SHA=... ARCHIVE_SHA=...`），再执行下列 `set -e` 硬门禁命令；未设置变量或任一祖先检查失败都会立即终止，绝不执行 `git branch -d`：

```sh
set -e
FEATURE_BRANCH=feat/m1-stage-acceptance
# 新开 shell 时先运行：export IMPLEMENTATION_SHA=... ARCHIVE_SHA=...
: "${IMPLEMENTATION_SHA:?must set IMPLEMENTATION_SHA}"
: "${ARCHIVE_SHA:?must set ARCHIVE_SHA}"
git switch main
git pull --ff-only origin main
git merge-base --is-ancestor "$IMPLEMENTATION_SHA" HEAD
git merge-base --is-ancestor "$ARCHIVE_SHA" HEAD
git branch -d "$FEATURE_BRANCH"
git status --short --branch
```

2. **仓库内归档索引终态补记**：从最新 `main` 切出短文档分支（如 `docs/m1-finalize-pr-record`），在 `docs/archive/m1-stage-acceptance/README.md` 与 `docs/m1-provider-contract.md` 中将 M1.4 表的「PR 待创建」补记为最终 `PR #<PR_NUM>` 链接与 `MERGE_SHA`（保持原实现 SHA 与三平台 CI 链接不变），提交 `docs(m1): 补记 M1.4 最终 PR 与合并提交` 并经 PR 合入 `main` 后同步清理该短分支。
3. **仓库外父级工作区文档回写**：单独回写位于 `arbitrate-rs/` Git 仓库之外的三份父级文档，并在最终签收汇报中显式记录同步路径与内容（三文件不受 `arbitrate-rs` Git 跟踪）：
   - `../plans/m1-providers.md`：更新顶部签收状态（填入最终 `PR #<PR_NUM>` 与 `MERGE_SHA`）、勾选 §2 M1.4 全部 **16 项**验收清单、校准 §3 实际签名（`TransportClient`、`AnthropicProvider`/`GeminiProvider` 构造器、`Catalogue` 单进程发布者）与 §4 偏差总表、更新 §7；
   - `../plans/m0-scaffold-core.md`：在 §3 回写 `arbitrate-core::types`（M1.0 新增 `Message`/`ChatResponse`）与 `arbitrate-core::{pricing,budget}`（M1.3 新增只读编译表查询 `embedded_rate`/`embedded_limit`）；
   - `../seek-rust-rewrite-plan.md`：确认 Global Constraints 无冲突，标注 M1 已签收及下一阶段进入 **M2（状态 + 工具 + headless agent）** 的 `plans/m2-headless-agent.md` 详细拆分。[项目 GitHub 集成流程](../../../AGENTS.md)

## 验收记录

- **基线提交（`BASE`）**：`bef97c72aec2da6f07547eebeed37a4ee5899f11`（PR #8 合并提交）
- **功能分支**：`feat/m1-stage-acceptance`
- **实现提交（`IMPLEMENTATION_SHA`）**：`d9b5066560a5da520653d103affd765f7315ca6a`
  - `beab795` `fix(test): 修复回环 SSE 写端断连时的通知竞争`
  - `9c89664` `test(deepseek): 补充工具端点响应头与正文超时回归`
  - `defcd10` `test(providers): 补充跨 provider 请求序列化确定性回归`
  - `d9b5066` `test(providers): 添加手动双门控在线冒烟测试入口`
- **本机验证（`aarch64-apple-darwin` / Rust `1.90.0 (1159e78c4 2025-09-14)`）**：
  - `git diff --exit-code bef97c72aec2da6f07547eebeed37a4ee5899f11 d9b5066560a5da520653d103affd765f7315ca6a -- Cargo.lock assets ':(glob)**/Cargo.toml' crates/arbitrate-core` 通过（零差异）
  - `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo build --workspace --locked` 全部通过
  - `cargo test --workspace --locked`：73 套件共 488 passed、0 failed、5 ignored（既有 2 个显式生成器 + 新增 3 个手动双门控在线冒烟）
  - `cargo test -p arbitrate-llm --release --locked --test http_fixture --test opencatalog_fetch`：13 passed、0 failed（验证 `arbitrate/0.1.0` UA）
- **三平台原生 CI（[Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298)，`headSha = d9b5066560a5da520653d103affd765f7315ca6a`）**：
  - `test (ubuntu-latest)`：`completed / success`（含 `cargo-deny` 依赖审计与 `musl` 检查）— [Linux job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145787)
  - `test (macos-latest)`：`completed / success` — [macOS job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145923)
  - `test (windows-latest)`：`completed / success`（含 `Windows build`）— [Windows job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145408)
- **手工在线门控（8 项）**：均显式登记为「未运行（未验证）」，详见 [M1 Provider 契约与验收](../../m1-provider-contract.md#手工在线门控分项状态8-项)。
- **归档与 PR 状态**：已生成 [M1.4 交付归档](../../archive/m1-stage-acceptance/README.md) 及逐字节一致快照 `docs/archive/m1-stage-acceptance/2026-12-02-m1-plan9-stage-acceptance.md`；本批 PR 待创建，合并后在仓库内补记最终 PR 与合并提交并同步回写三份仓库外父级文档。
