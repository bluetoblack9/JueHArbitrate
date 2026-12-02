# M1.2 批 E 第二段 Anthropic 与 Gemini 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**目标**　交付 Anthropic Messages 和 Gemini streamGenerateContent 两个流式适配器，完成批 E 的四类 Provider。

**架构**　`arbitrate-llm` 复用现有 HTTP transport，从 OpenAI 提取通用 SSE 分帧、取消和背压处理。每个适配器独立构造 wire 请求、解释服务端事件并决定正常终态。

**技术栈**　Rust 1.90.0、edition 2024、锁定的 reqwest/rustls、Tokio、Serde 和 serde_json。

## 全局约束

- 执行基线为 `6e5cefe3c6d1aedacb4803dd82265a696de724b2`（PR #6 合并提交）。功能分支 `feat/m1-llm-batch-e-anthropic-gemini`。遵循工作区父级 `plans/m1-providers.md` 的 M1.2、M1.4、§3 和 §4，以及当前仓库的 [M1 Provider 契约](../../m1-provider-contract.md)。
- 上游 `cb27b90d2979f5f840526100b28ade586d034df9` 仅静态核对 `pkg/llm/provider/{anthropic,gemini}/client.go` 与 `pkg/llm/llm.go`。测试使用 Rust 回环替身、合成密钥和由规格推导的期望，回环构造参数关闭系统代理。
- 在 `arbitrate-llm` 的现有 serde_json 依赖上启用 `raw_value`，保留 Anthropic 回放工具参数的数值精度。保持其他依赖声明、Cargo.lock 和冻结资产字节。两个网络 crate 仍分别只依赖 core。继续使用 M1.0 的产品 UA。`session_id` 由 OpenAI 和 Compatible 消费。目录、刷新与安装归 M1.3 批 F。M2 负责 endpoint 和模型选择、领域消息投影、计费、consumer 接线和 Anthropic 默认输出预算 16384。
- 单次 POST，无自动重试和重定向。启动失败直接返回 `ProviderError`。开流后致命失败发一次 `ErrorEvent`，队列内已有事件保持顺序，随后关闭。请求错误与读流错误统一剥离 reqwest URL。非 2xx 只返回状态码，不读取错误正文。
- 正常结束由适配器决定。OpenAI 系识别 `[DONE]`，也在干净 EOF 结束。Anthropic 只在 `message_stop` 发 `TurnDone`，提前干净 EOF 静默关闭。Gemini 在干净 EOF 归并 usage 和 finish reason。Anthropic 和 Gemini 对 `[DONE]` 按无效 JSON 处理。
- 原始行上限 1 MiB，计 CR、排除 LF。仅校验 `data:` 负载的 UTF-8，裁剪 Unicode 空白，忽略空负载、事件名、注释等非 data 行。干净 EOF 消费最后未换行的有效 data 行，传输失败时丢弃未完成行。事件通道 16 格，保留一格交付终态。watch 变为 true 或最后一个 sender 关闭时停止，接收器丢弃时释放连接。
- 实施从 Task 1 开始，Task 2 和 Task 3 均依赖 Task 1。可分配独立 provider 文件给较小模型，主模型集中审核协议语义、串行登记 `src/lib.rs` 的导出、复验和集成。命令从仓库根执行。各 task 简写的 `src/`、`tests/` 指 `crates/arbitrate-llm/` 下的文件。

## 执行前核对

先核对当前分支、工作区及执行基线。本地已有计划指定的功能分支时继续使用。全新 checkout 从 `main` 执行 `git pull --ff-only origin main` 后创建该功能分支。若 `main` 已超过计划基线，复核 llm、共享 fixture 和 CI 的差异后登记本次执行基线，并将 Task 4 的比较基线同步更新。仅克隆 Rust 仓库时，以仓库内的 [M1 Provider 契约](../../m1-provider-contract.md)、[上游锁定参照](../../../UPSTREAM-REFERENCE.txt) 以及本计划中的请求和流验收用例为执行依据。

```sh
git status --short --branch
git branch --show-current
git merge-base --is-ancestor 6e5cefe3c6d1aedacb4803dd82265a696de724b2 HEAD
```

## 文件分工

| Task | 文件 | 验证 |
| --- | --- | --- |
| 1　复用 SSE 传输 | 新增 `crates/arbitrate-llm/src/sse.rs`，调整 `src/openai.rs`、`src/openai/wire.rs` 和 `src/lib.rs`，移除迁移后的 `src/openai/stream.rs` | `src/sse.rs` 单测，以及现有 `tests/openai.rs`、`tests/compatible.rs` 和 `tests/provider_interface.rs` |
| 2　Anthropic | 新增 `crates/arbitrate-llm/src/anthropic.rs`、`src/anthropic/wire.rs` 和 `src/anthropic/stream.rs`，修改 `src/lib.rs` 和 `crates/arbitrate-llm/Cargo.toml` | 新增 `crates/arbitrate-llm/tests/anthropic.rs`，复用仓库根 `tests/support/mock_http.rs` |
| 3　Gemini | 新增 `crates/arbitrate-llm/src/gemini.rs`，修改 `src/lib.rs` | 新增 `crates/arbitrate-llm/tests/gemini.rs`，复用同一个回环替身 |
| 4　验收与归档 | 本计划、`docs/m1-provider-contract.md`、归档快照 | 本地工作区验证、对应 SHA 的三平台原生 CI、PR 检查 |

### Task 1 提取通用 SSE 读取并保留 OpenAI 行为

**文件**　`src/sse.rs`、`src/openai.rs`、`src/openai/wire.rs`、`src/openai/stream.rs`、`src/lib.rs`。现有 OpenAI、Compatible 和 Provider 接口测试保持通过。

**接口**　`sse::open` 接收请求构造器、取消信号和一个请求独立的解码器。解码器返回普通事件，终态由 pump 通过预留容量发送。`ingest` 的普通事件只使用 `TextDelta`、`ToolCallDone`。`finish` 的普通事件先于 `TurnDone`。干净 EOF 下返回 `None` 时直接关流。流读失败时不会调用 `finish`。

- [x] **先添加分帧层测试并观察 RED**

在 `src/lib.rs` 添加 `mod sse;`。新建 `src/sse.rs`，先加入以下探针测试。第一个用例验证标记由解码器解释。第二个通过回环 HTTP，在解码器收尾时触发取消，验证正常 EOF 与取消竞争时仍交付终止错误。

```rust
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

#[cfg(test)]
mod decoder_tests {
    use super::*;

    #[derive(Default)]
    struct Probe {
        stopped: bool,
        cancel_on_finish: Option<watch::Sender<bool>>,
    }

    impl Decoder for Probe {
        fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
            self.stopped = payload == "provider-stop";
            if self.stopped {
                Ok(Vec::new())
            } else {
                Ok(vec![Event::TextDelta(payload.into())])
            }
        }

        fn is_finished(&self) -> bool {
            self.stopped
        }

        fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
            if let Some(cancel) = self.cancel_on_finish {
                cancel.send(true).unwrap();
            }
            self.stopped.then(|| (Vec::new(), TurnDone {
                finish_reason: "fixture".into(),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
            }))
        }
    }

    #[tokio::test]
    async fn decoder_owns_stop_marker_and_clean_eof_policy() {
        let (tx, mut rx) = mpsc::channel(2);
        let (_cancel, mut signal) = watch::channel(false);
        let mut decoder = Probe::default();
        let mut line = Line::default();
        line.push(b"data: [DONE]").unwrap();
        assert!(matches!(
            read_line(&line, &mut decoder, &mut signal, &tx).await.unwrap(),
            LineAction::Continue
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::TextDelta(text)) if text == "[DONE]"
        ));
        assert!(Probe::default().finish().is_none());
        line.clear();
        line.push(b"data: provider-stop").unwrap();
        assert!(matches!(
            read_line(&line, &mut decoder, &mut signal, &tx).await.unwrap(),
            LineAction::Done
        ));
        assert_eq!(decoder.finish().unwrap().1.finish_reason, "fixture");
    }

    #[tokio::test]
    async fn decoder_cancellation_wins_during_silent_eof() {
        use std::time::Duration;

        let server = mock_http::MockHttp::start(vec![mock_http::Reply::Sse {
            chunks: Vec::new(),
            delay_ms: 0,
        }]);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let builder = client.post(format!("http://{}", server.addr));
        let (cancel, signal) = watch::channel(false);
        let probe = Probe {
            cancel_on_finish: Some(cancel),
            ..Probe::default()
        };
        let wait = Duration::from_secs(3);
        let mut events = tokio::time::timeout(wait, open(builder, signal, probe))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(wait, events.recv()).await.unwrap(),
            Some(Event::ErrorEvent(ProviderError::Cancelled))
        ));
        assert!(
            tokio::time::timeout(wait, events.recv())
                .await
                .unwrap()
                .is_none()
        );
    }
}
```

运行 `cargo test -p arbitrate-llm --locked --lib decoder_`，预期编译失败，缺少共享 `Decoder`、`Line` 和 `read_line`。

- [x] **迁移既有分帧、取消逻辑和对象解码器**

将 `src/openai/stream.rs` 的 `Line`、`LINE_LIMIT`、`LineAction`、`send_data_event` 和 `mod tests` 原样移入 `src/sse.rs`，保留上一步的 `decoder_tests`。从 `src/openai/wire.rs` 迁移 `WireObject` 定义及其完整 Deserialize 实现到同一文件。将结构体声明改为 `pub(crate) struct WireObject<T>(pub(crate) T);`，迁入 `std::fmt`、`std::marker::PhantomData`、`serde::{Deserialize, Deserializer}`、`serde::de::{MapAccess, Visitor, value::MapAccessDeserializer}` 导入。OpenAI wire 只保留所需的 `use serde::{Deserialize, Serialize};`，使用 `use crate::sse::WireObject;`。现有 OpenAI 线上的 JSON 解析和对象/null 兼容行为保持原样。

在 `src/sse.rs` 添加 `use reqwest::{RequestBuilder, Response};`、`use tokio::sync::{mpsc, watch};` 和 `use crate::{Event, ProviderError, TurnDone};`。加入下列开流和读取实现。

```rust
pub(crate) trait Decoder: Send + 'static {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError>;
    fn is_finished(&self) -> bool;
    fn finish(self) -> Option<(Vec<Event>, TurnDone)>;
}

pub(crate) async fn open(
    builder: RequestBuilder,
    mut cancel: watch::Receiver<bool>,
    decoder: impl Decoder,
) -> Result<mpsc::Receiver<Event>, ProviderError> {
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(ProviderError::Cancelled);
    }
    let response = tokio::select! {
        biased;
        _ = cancel.wait_for(|flag| *flag) => return Err(ProviderError::Cancelled),
        response = builder.send() => response.map_err(ProviderError::transport)?,
    };
    if !response.status().is_success() {
        return Err(ProviderError::HttpStatus {
            status: response.status().as_u16(),
        });
    }

    let (tx, rx) = mpsc::channel(16);
    // Reserve the terminal slot before starting the background reader.
    let terminal = tx.clone().reserve_owned().await.map_err(|_| {
        ProviderError::InvalidStream("event receiver closed during setup")
    })?;
    tokio::spawn(pump(response, cancel, tx, terminal, decoder));
    Ok(rx)
}

async fn pump(
    response: Response,
    mut cancel: watch::Receiver<bool>,
    tx: mpsc::Sender<Event>,
    terminal: mpsc::OwnedPermit<Event>,
    decoder: impl Decoder,
) {
    let result = read_turn(response, &mut cancel, &tx, decoder).await;
    let event = match result {
        Ok(Some(done)) => Event::TurnDone(done),
        Ok(None) => return,
        Err(error) => Event::ErrorEvent(error),
    };
    if !tx.is_closed() {
        drop(terminal.send(event));
    }
}

async fn read_turn(
    mut response: Response,
    cancel: &mut watch::Receiver<bool>,
    tx: &mpsc::Sender<Event>,
    mut decoder: impl Decoder,
) -> Result<Option<TurnDone>, ProviderError> {
    let mut line = Line::default();

    'reading: loop {
        let chunk = tokio::select! {
            biased;
            _ = tx.closed() => return Ok(None),
            _ = cancel.wait_for(|flag| *flag) => return Err(ProviderError::Cancelled),
            chunk = response.chunk() => chunk.map_err(ProviderError::transport)?,
        };
        let Some(chunk) = chunk else {
            if matches!(
                read_line(&line, &mut decoder, cancel, tx).await?,
                LineAction::Closed
            ) {
                return Ok(None);
            }
            break;
        };
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            let Some(bytes) = part.strip_suffix(b"\n") else {
                line.push(part)?;
                continue;
            };
            line.push(bytes)?;
            match read_line(&line, &mut decoder, cancel, tx).await? {
                LineAction::Continue => line.clear(),
                LineAction::Done => break 'reading,
                LineAction::Closed => return Ok(None),
            }
        }
    }

    drop(response);
    let done = if let Some((events, done)) = decoder.finish() {
        for event in events {
            if !send_data_event(tx, cancel, event).await? {
                return Ok(None);
            }
        }
        Some(done)
    } else {
        None
    };
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(ProviderError::Cancelled);
    }
    Ok(done)
}

async fn read_line(
    line: &Line,
    decoder: &mut impl Decoder,
    cancel: &mut watch::Receiver<bool>,
    tx: &mpsc::Sender<Event>,
) -> Result<LineAction, ProviderError> {
    let Some(payload) = line.payload()? else {
        return Ok(LineAction::Continue);
    };
    for event in decoder.ingest(payload)? {
        if !send_data_event(tx, cancel, event).await? {
            return Ok(LineAction::Closed);
        }
    }
    if decoder.is_finished() {
        Ok(LineAction::Done)
    } else {
        Ok(LineAction::Continue)
    }
}
```

- [x] **将 OpenAI 接入共享 SSE 层**

在 `src/openai.rs` 添加 `use crate::sse::{self, Decoder};` 及 `use crate::{Event, TurnDone};`，保留 `watch`，移除 `mpsc` 导入和 `mod stream;`，删除已迁移的 `src/openai/stream.rs`。新增以下私有状态包装。OpenAI 仍在首次 `[DONE]` 停流，按原次序发工具调用与最终使用量。

```rust
#[derive(Default)]
struct StreamState {
    wire: wire::State,
    stopped: bool,
}

impl Decoder for StreamState {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
        if payload == "[DONE]" {
            self.stopped = true;
            return Ok(Vec::new());
        }
        self.wire.ingest(payload)
            .map(|text| text.into_iter().map(Event::TextDelta).collect())
            .map_err(ProviderError::Decode)
    }

    fn is_finished(&self) -> bool {
        self.stopped
    }

    fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
        let (tools, done) = self.wire.finish();
        Some((tools.into_iter().map(Event::ToolCallDone).collect(), done))
    }
}
```

将 OpenAI 的 `chat_stream` 替换为以下实现。保留已有构造器、`name` 和 wire。

```rust
fn chat_stream<'a>(
    &'a self,
    request: &'a ChatRequest,
    cancel: watch::Receiver<bool>,
) -> ProviderFuture<'a> {
    Box::pin(async move {
        if *cancel.borrow() || cancel.has_changed().is_err() {
            return Err(ProviderError::Cancelled);
        }
        let body = wire::encode(request).map_err(ProviderError::Encode)?;
        let builder = self
            .transport
            .openai_request(self.endpoint.clone(), &request.session_id)
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(&self.api_key)
            .body(body);
        sse::open(builder, cancel, StreamState::default()).await
    })
}
```

- [x] **验证 GREEN 与既有适配器的回归**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked
git diff --check
```

预期两项新增探针测试通过。OpenAI 原有请求字节、EOF、超时、满队列取消和断连测试全部通过。Compatible 仍直接委托 OpenAI。此任务的文件差异限于 SSE 提取和 OpenAI 模块接线。

- [x] **提交共享传输重构**

```sh
git add crates/arbitrate-llm/src/lib.rs crates/arbitrate-llm/src/sse.rs crates/arbitrate-llm/src/openai.rs crates/arbitrate-llm/src/openai/wire.rs crates/arbitrate-llm/src/openai/stream.rs
git commit -m "refactor(llm): 提取通用 Provider SSE 读取"
```

### Task 2 实现 Anthropic Messages 适配器

**文件**

- 新增 `crates/arbitrate-llm/src/anthropic.rs`，负责构造器、HTTP 请求和路由。
- 新增 `crates/arbitrate-llm/src/anthropic/wire.rs` 与 `crates/arbitrate-llm/src/anthropic/stream.rs`，分别负责请求转换和响应状态。
- 修改 `crates/arbitrate-llm/src/lib.rs`，声明私有 `mod anthropic;` 并公开 `AnthropicProvider` 与 `DEFAULT_ANTHROPIC_BASE_URL`。
- 修改 `crates/arbitrate-llm/Cargo.toml`，仅在已锁定的 serde_json 上启用 `raw_value`。
- 新增 `crates/arbitrate-llm/tests/anthropic.rs`，复用 `tests/support/mock_http.rs` 的本机回环服务器。

**接口**

`AnthropicProvider::new(base_url: &str, api_key: &str, use_system_proxy: bool) -> Result<Self, ProviderError>`。实现现有 `Provider`，`name()` 返回 `"Anthropic"`。默认 base 为 `https://api.anthropic.com`。调用 Task 1 的私有 `sse::open(builder, cancel, decoder).await`，每次请求构造独立的 `stream::AnthropicDecoder`，事件沿用现有 `Event` 和 `TurnDone`。

- [x] **写 HTTP 与 SSE 测试**

写入 `crates/arbitrate-llm/tests/anthropic.rs`。使用 M1.0 的共享领域样例验证适用字段的投影和完整请求。所有请求使用回环 fixture 与合成 key。

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

use std::sync::mpsc as sync_mpsc;
use std::time::Duration;

use arbitrate_llm::{
    AnthropicProvider, ChatRequest, Event, Message, Provider, ProviderError, ToolCall, ToolDef,
    TurnDone,
};
use mock_http::{MockHttp, Reply};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(3);
const KEY: &str = "synthetic-anthropic";
const TEXT: &str = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"first\"}}\n\n";
const STOP: &str = "data: {\"type\":\"message_stop\"}\n\n";

fn request() -> ChatRequest {
    ChatRequest {
        model: "fixture-model".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 256,
        session_id: "not-for-anthropic".into(),
    }
}

fn message(role: &str, content: &str) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        tool_calls: Vec::new(),
        tool_call_id: String::new(),
        tool_name: String::new(),
    }
}

fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

fn tool_result(id: &str, content: &str) -> Message {
    Message {
        tool_call_id: id.into(),
        tool_name: "ignored".into(),
        ..message("tool", content)
    }
}

fn provider(server: &MockHttp) -> AnthropicProvider {
    AnthropicProvider::new(&format!("http://{}/gateway", server.addr), KEY, false).unwrap()
}

fn sse(chunks: &[&str]) -> Reply {
    Reply::Sse {
        chunks: chunks.iter().map(|chunk| (*chunk).into()).collect(),
        delay_ms: 0,
    }
}

async fn open(
    provider: &AnthropicProvider,
    request: &ChatRequest,
    cancel: watch::Receiver<bool>,
) -> Result<mpsc::Receiver<Event>, ProviderError> {
    timeout(WAIT, provider.chat_stream(request, cancel))
        .await
        .expect("stream startup took too long")
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Option<Event> {
    timeout(WAIT, events.recv())
        .await
        .expect("stream did not yield or close")
}

async fn assert_done(
    events: &mut mpsc::Receiver<Event>,
    finish_reason: &str,
    input_tokens: i64,
    output_tokens: i64,
) {
    let expected = TurnDone {
        finish_reason: finish_reason.into(),
        input_tokens,
        output_tokens,
        cached_input_tokens: 0,
    };
    assert!(matches!(next(events).await, Some(Event::TurnDone(done)) if done == expected));
    assert!(next(events).await.is_none());
}

#[tokio::test]
async fn anthropic_request_wire() {
    let server = MockHttp::start(vec![sse(&[STOP])]);
    let provider = provider(&server);
    assert_eq!(provider.name(), "Anthropic");

    // M2 owns the domain-to-request projection. Exercise its applicable fields here.
    let mut shared = provider_messages::sample_turn()
        .into_iter()
        .map(|source| Message {
            tool_call_id: source.tool_call_id,
            tool_name: source.name,
            tool_calls: source
                .tool_calls
                .into_iter()
                .map(|t| call(&t.id, &t.name, &t.arguments))
                .collect(),
            ..message(&source.role, &source.content)
        });
    let user = shared.next().unwrap();
    let mut assistant = shared.next().unwrap();
    assistant.content = "checking".into();
    assistant.tool_calls.push(call("b", "read_file", ""));
    let result = shared.next().unwrap();

    let mut request = request();
    request.messages = vec![
        message("system", "policy"),
        user,
        message("assistant", "plain"),
        assistant,
        result,
        tool_result("b", ""),
        message("user", "followup"),
        tool_result("call-1", "again"),
        message("system", "later"),
    ];
    request.tools.push(ToolDef {
        name: "read_file".into(),
        description: "Find".into(),
        schema: json!({"type": "object"}),
    });
    let (_cancel, watcher) = watch::channel(false);
    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert_done(&mut events, "", 0, 0).await;

    let recorded = server.requests.lock().unwrap();
    let [sent] = recorded.as_slice() else {
        panic!("expected one request, got {}", recorded.len());
    };
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/gateway/v1/messages");
    let header = |name: &str| {
        sent.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
    };
    assert_eq!(header("x-api-key"), Some(KEY.as_bytes()));
    assert_eq!(header("anthropic-version"), Some(b"2023-06-01".as_slice()));
    assert_eq!(header("content-type"), Some(b"application/json".as_slice()));
    assert_eq!(header("accept"), Some(b"text/event-stream".as_slice()));
    assert!(header("user-agent").unwrap().starts_with(b"arbitrate/"));
    assert_eq!(header("authorization"), None);
    assert_eq!(header("x-opencode-session"), None);
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "fixture-model", "max_tokens": 256, "system": "policy",
            "messages": [
                {"role":"user","content":"资料"},
                {"role":"assistant","content":"plain"},
                {"role":"assistant","content":[
                    {"type":"text","text":"checking"},
                    {"type":"tool_use","id":"call-1","name":"read_file","input":{"path":"a"}},
                    {"type":"tool_use","id":"b","name":"read_file","input":{}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"call-1","content":"document text"},
                    {"type":"tool_result","tool_use_id":"b"}
                ]},
                {"role":"user","content":"followup"},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":"again"}]},
                {"role":"system","content":"later"}
            ],
            "tools": [{"name":"read_file","description":"Find","input_schema":{"type":"object"}}],
            "stream": true
        })
    );
}

#[tokio::test]
async fn anthropic_optional_fields() {
    let server = MockHttp::start(vec![sse(&[STOP]); 3]);
    let provider = provider(&server);
    let mut request = request();
    request.messages.push(message("system", ""));
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(call("a", "lookup", ""));
    request.messages.push(assistant);
    let (_cancel, watcher) = watch::channel(false);
    for _ in 0..2 {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert_done(&mut events, "", 0, 0).await;
    }
    request.messages.pop();
    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert_done(&mut events, "", 0, 0).await;

    let records = server.requests.lock().unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].raw_body, records[1].raw_body);
    assert_eq!(
        serde_json::from_str::<Value>(&records[0].body).unwrap(),
        json!({
            "model": "fixture-model",
            "messages": [{"role":"assistant","content":[{"type":"tool_use","id":"a","name":"lookup","input":{}}]}],
            "max_tokens": 256, "stream": true
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&records[2].body).unwrap(),
        json!({
            "model":"fixture-model", "messages": [], "max_tokens": 256, "stream": true
        })
    );
}

#[tokio::test]
async fn anthropic_preserves_tool_input_numbers_and_request_bytes() {
    const ARGUMENTS: &str = r#"{"limit":18446744073709551617,"amount":0.1234567890123456789}"#;
    let server = MockHttp::start(vec![sse(&[STOP]); 2]);
    let mut request = request();
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(call("a", "lookup", ARGUMENTS));
    request.messages.push(assistant);
    let (_cancel, watcher) = watch::channel(false);

    for _ in 0..2 {
        let adapter = provider(&server);
        let mut events = open(&adapter, &request, watcher.clone()).await.unwrap();
        assert_done(&mut events, "", 0, 0).await;
    }

    let records = server.requests.lock().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records[0].body.contains(&format!("\"input\":{ARGUMENTS}")));
    assert_eq!(records[0].raw_body, records[1].raw_body);
}

#[tokio::test]
async fn anthropic_startup_errors() {
    let server = MockHttp::start(vec![]);
    let adapter = provider(&server);
    let mut request = request();
    let (_cancel, watcher) = watch::channel(false);
    for max_tokens in [0, -1] {
        request.max_tokens = max_tokens;
        assert!(matches!(
            open(&adapter, &request, watcher.clone()).await,
            Err(ProviderError::RequestConfig(_))
        ));
    }
    request.max_tokens = 256;
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(call("a", "lookup", "{bad"));
    request.messages.push(assistant);
    assert!(matches!(
        open(&adapter, &request, watcher.clone()).await,
        Err(ProviderError::Encode(_))
    ));
    assert!(server.requests.lock().unwrap().is_empty());
    request.messages.clear();

    for status in [429, 503] {
        let server = MockHttp::start(vec![
            Reply::Json {
                status,
                body: "synthetic-error-body".into(),
            },
            sse(&[STOP]),
        ]);
        let error = open(&provider(&server), &request, watcher.clone())
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::HttpStatus { status: actual } if actual == status));
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains(KEY));
        assert!(!rendered.contains("synthetic-error-body"));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

const FRAMES: &str = r#"{"type":"message_start","message":{"usage":{"input_tokens":17,"output_tokens":2,"cache_read_input_tokens":13}}}
{"type":"ping"}
{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ignored start text"}}
{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"查找"}}
{"type":"content_block_start","index":7,"content_block":{"type":"tool_use","id":"a","name":"lookup","input":{}}}
{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"b","name":"lookup","input":{}}}
{"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"{\"q\":"}}
{"type":"content_block_delta","index":99,"delta":{"type":"input_json_delta","partial_json":"ignored"}}
{"type":"content_block_stop","index":2}
{"type":"content_block_stop","index":2}
{"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"\"rust\"}"}}
{"type":"content_block_stop","index":7}
{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}
{"type":"message_delta","delta":{"stop_reason":""},"usage":{"output_tokens":9,"input_tokens":"ignored by message_delta"}}"#;

#[tokio::test]
async fn anthropic_stream_orders_events() {
    let mut chunks = vec![": keepalive\r\n\r\nevent: message_start\r\ndata: {\"type\":".into()];
    let mut lines = FRAMES.lines();
    chunks.push(format!(
        "{}\r\n\r\n",
        lines.next().unwrap().split_once(':').unwrap().1
    ));
    chunks.extend(lines.map(|line| format!("data: {line}\n\n")));
    chunks.push(STOP.into());
    let (disconnected_tx, disconnected_rx) = sync_mpsc::channel();
    let mut with_tail = chunks.clone();
    with_tail.push(TEXT.into());
    let mut scripts = vec![
        Reply::Sse {
            chunks: with_tail,
            delay_ms: 0,
        },
        Reply::SseUntilDisconnect {
            chunks,
            body_sent: None,
            disconnected: disconnected_tx,
        },
    ];
    let start = format!("data: {}\n\n", FRAMES.lines().next().unwrap());
    for reason in ["", "end_turn", "max_tokens"] {
        let delta = format!(
            "data: {}\n\n",
            json!({"type": "message_delta", "delta": {"stop_reason": reason}})
        );
        scripts.push(sse(&[&start, &delta, STOP]));
    }
    let server = MockHttp::start(scripts);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);

    for _ in 0..2 {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "查找"));
        assert!(
            matches!(next(&mut events).await, Some(Event::ToolCallDone(tool)) if tool == call("b", "lookup", ""))
        );
        assert!(
            matches!(next(&mut events).await, Some(Event::ToolCallDone(tool)) if tool == call("a", "lookup", r#"{"q":"rust"}"#))
        );
        assert_done(&mut events, "tool_use", 17, 9).await;
    }
    tokio::task::spawn_blocking(move || disconnected_rx.recv_timeout(WAIT))
        .await
        .unwrap()
        .unwrap();
    for reason in ["", "end_turn", "max_tokens"] {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert_done(&mut events, reason, 17, 2).await;
    }
}

#[tokio::test]
async fn anthropic_clean_eof_is_silent() {
    let inflight = concat!(
        "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"pending\",\"name\":\"lookup\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
    );
    let server = MockHttp::start(vec![sse(&[TEXT, inflight]), sse(&[])]);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);
    let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "first"));
    assert!(next(&mut events).await.is_none());
    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert!(next(&mut events).await.is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn anthropic_stream_error_is_terminal() {
    let server = MockHttp::start(vec![
        sse(&[TEXT, "data: {broken\n\n"]),
        sse(&[TEXT, "data: [DONE]\n\n"]),
        Reply::Truncated {
            status: 200,
            prefix: TEXT.as_bytes().to_vec(),
            missing: 8,
        },
    ]);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);
    for transport_error in [false, false, true] {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "first"));
        let event = next(&mut events).await;
        if transport_error {
            assert!(matches!(
                event,
                Some(Event::ErrorEvent(ProviderError::Transport(_)))
            ));
        } else {
            assert!(matches!(
                event,
                Some(Event::ErrorEvent(ProviderError::Decode(_)))
            ));
        }
        assert!(next(&mut events).await.is_none());
    }
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}
```

- [x] **运行 RED**

`cargo test -p arbitrate-llm --locked --test anthropic`

预期首次因 `AnthropicProvider` 尚未导出而报 unresolved import。

- [x] **接入 HTTP、请求编码和 SSE 状态**

将 `crates/arbitrate-llm/Cargo.toml` 中的 serde_json 声明替换为下行。继续使用 `--locked`，现有锁文件已包含 serde_json，该 feature 无额外依赖。

```toml
serde_json = { workspace = true, features = ["raw_value"] }
```

在 `crates/arbitrate-llm/src/lib.rs` 添加 `mod anthropic;` 与 `pub use anthropic::{AnthropicProvider, DEFAULT_ANTHROPIC_BASE_URL};`。

写入 `crates/arbitrate-llm/src/anthropic.rs`。HTTP 错误与取消由 Task 1 统一处理，Transport 保证单次请求并保留基址目录。

```rust
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Method, Url};
use tokio::sync::watch;

use crate::sse;
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, Transport, TransportClient};
use crate::{ChatRequest, Provider, ProviderError, ProviderFuture};

mod stream;
mod wire;

pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

pub struct AnthropicProvider {
    api_key: HeaderValue,
    transport: Transport,
}

impl AnthropicProvider {
    pub fn new(
        base_url: &str,
        api_key: &str,
        use_system_proxy: bool,
    ) -> Result<Self, ProviderError> {
        let invalid_base = || ProviderError::RequestConfig("invalid Anthropic base URL".into());
        let base = Url::parse(base_url).map_err(|_| invalid_base())?;
        if !matches!(base.scheme(), "http" | "https")
            || !base.has_host()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(invalid_base());
        }
        let mut api_key = HeaderValue::from_str(api_key)
            .map_err(|_| ProviderError::RequestConfig("invalid Anthropic API key header".into()))?;
        api_key.set_sensitive(true);
        let client = TransportClient::new(HeaderMap::new(), use_system_proxy)
            .map_err(ProviderError::transport)?;
        Ok(Self {
            api_key,
            transport: Transport::new(client, base, DEFAULT_REQUEST_TIMEOUT),
        })
    }
}

impl Provider for AnthropicProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() || cancel.has_changed().is_err() {
                return Err(ProviderError::Cancelled);
            }
            if request.max_tokens <= 0 {
                return Err(ProviderError::RequestConfig(
                    "Anthropic max_tokens must be positive".into(),
                ));
            }
            let body = wire::encode(request).map_err(ProviderError::Encode)?;
            let builder = self
                .transport
                .request(Method::POST, "v1/messages")
                .map_err(ProviderError::RequestConfig)?
                .header("x-api-key", self.api_key.clone())
                .header("anthropic-version", "2023-06-01")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "text/event-stream")
                .body(body);
            sse::open(builder, cancel, stream::AnthropicDecoder::default()).await
        })
    }

    fn name(&self) -> &str {
        "Anthropic"
    }
}
```

写入 `crates/arbitrate-llm/src/anthropic/wire.rs`。仅提取首条 system，后续 system 按上游保留原 role。空 tool result 内容与空 ID 按固定上游省略，空工具参数发送 `{}`。非空参数用 `RawValue` 验证完整 JSON 并直接嵌入请求，避免把长整数或小数转换成浮点值。Rust 将空历史的 `messages` 编码为 `[]`，固定 Go 上游的 nil 切片在该边界编码为 `null`。Serde DTO 固定顶层字段顺序。

```rust
use serde::Serialize;
use serde_json::{Value, value::RawValue};

use crate::{ChatRequest, Message};

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    max_tokens: i64,
    #[serde(skip_serializing_if = "str::is_empty")]
    system: &'a str,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Tool<'a>>,
    stream: bool,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: Content<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Content<'a> {
    Text(&'a str),
    Blocks(Vec<Block<'a>>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block<'a> {
    Text {
        text: &'a str,
    },
    ToolUse {
        #[serde(skip_serializing_if = "str::is_empty")]
        id: &'a str,
        #[serde(skip_serializing_if = "str::is_empty")]
        name: &'a str,
        input: &'a RawValue,
    },
    ToolResult {
        #[serde(skip_serializing_if = "str::is_empty")]
        tool_use_id: &'a str,
        #[serde(skip_serializing_if = "str::is_empty")]
        content: &'a str,
    },
}

#[derive(Serialize)]
struct Tool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
}

pub(super) fn encode(request: &ChatRequest) -> Result<Vec<u8>, serde_json::Error> {
    let (system, history) = match request.messages.split_first() {
        Some((first, rest)) if first.role == "system" => (first.content.as_str(), rest),
        _ => ("", request.messages.as_slice()),
    };
    let mut messages = Vec::new();
    let mut history = history.iter().peekable();
    while let Some(message) = history.next() {
        match message.role.as_str() {
            "tool" => {
                let mut blocks = vec![tool_result(message)];
                while let Some(result) = history.next_if(|message| message.role == "tool") {
                    blocks.push(tool_result(result));
                }
                messages.push(WireMessage {
                    role: "user",
                    content: Content::Blocks(blocks),
                });
            }
            "assistant" if !message.tool_calls.is_empty() => {
                let mut blocks = Vec::new();
                if !message.content.is_empty() {
                    blocks.push(Block::Text {
                        text: &message.content,
                    });
                }
                for call in &message.tool_calls {
                    let arguments = if call.arguments.is_empty() {
                        "{}"
                    } else {
                        call.arguments.as_str()
                    };
                    let input = serde_json::from_str::<&RawValue>(arguments)?;
                    blocks.push(Block::ToolUse {
                        id: &call.id,
                        name: &call.name,
                        input,
                    });
                }
                messages.push(WireMessage {
                    role: "assistant",
                    content: Content::Blocks(blocks),
                });
            }
            role => messages.push(WireMessage {
                role,
                content: Content::Text(&message.content),
            }),
        }
    }

    let tools = request
        .tools
        .iter()
        .map(|tool| Tool {
            name: &tool.name,
            description: &tool.description,
            input_schema: &tool.schema,
        })
        .collect();

    serde_json::to_vec(&Request {
        model: &request.model,
        max_tokens: request.max_tokens,
        system,
        messages,
        tools,
        stream: true,
    })
}

fn tool_result(message: &Message) -> Block<'_> {
    Block::ToolResult {
        tool_use_id: &message.tool_call_id,
        content: &message.content,
    }
}
```

写入 `crates/arbitrate-llm/src/anthropic/stream.rs`。上游忽略初始 block 文本和 tool input，只消费 delta。工具按 block stop 次序发射，零片段保留空字符串。提前正常 EOF 静默关流，`[DONE]` 产生解码错误。stop reason 保留最后一个非空原值，缓存 token 固定为 0。`message_delta.usage` 只读取 `output_tokens`，输入计数由 `message_start` 提供。Rust 在发送前校验正 max_tokens，HTTP 状态错误仅包含状态码。

```rust
use std::collections::HashMap;

use serde::Deserialize;

use crate::sse::{Decoder, WireObject};
use crate::{Event, ProviderError, ToolCall, TurnDone};

#[derive(Deserialize)]
struct Frame {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: Option<WireObject<StartedMessage>>,
    index: Option<i64>,
    content_block: Option<WireObject<ContentBlock>>,
    delta: Option<WireObject<Delta>>,
    usage: Option<WireObject<DeltaUsage>>,
}

#[derive(Deserialize)]
struct StartedMessage {
    usage: Option<WireObject<Usage>>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
}

#[derive(Deserialize)]
struct DeltaUsage {
    output_tokens: Option<i64>,
}

#[derive(Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    partial_json: Option<String>,
    stop_reason: Option<String>,
}

#[derive(Default)]
pub(super) struct AnthropicDecoder {
    tools: HashMap<i64, ToolCall>,
    input_tokens: i64,
    output_tokens: i64,
    finish_reason: String,
    finished: bool,
}

impl Decoder for AnthropicDecoder {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
        let frame: Option<WireObject<Frame>> =
            serde_json::from_str(payload).map_err(ProviderError::Decode)?;
        let Some(WireObject(frame)) = frame else {
            return Ok(Vec::new());
        };
        let index = frame.index.unwrap_or_default();
        let event = match frame.kind.as_deref() {
            Some("message_start") => {
                if let Some(WireObject(message)) = frame.message {
                    let usage = message.usage.map(|usage| usage.0);
                    self.input_tokens = usage
                        .as_ref()
                        .and_then(|usage| usage.input_tokens)
                        .unwrap_or_default();
                    self.output_tokens = usage
                        .and_then(|usage| usage.output_tokens)
                        .unwrap_or_default();
                }
                None
            }
            Some("content_block_start") => {
                if let Some(WireObject(block)) = frame.content_block
                    && block.kind.as_deref() == Some("tool_use")
                {
                    self.tools.insert(
                        index,
                        ToolCall {
                            id: block.id.unwrap_or_default(),
                            name: block.name.unwrap_or_default(),
                            arguments: String::new(),
                        },
                    );
                }
                None
            }
            Some("content_block_delta") => {
                frame
                    .delta
                    .and_then(|WireObject(delta)| match delta.kind.as_deref() {
                        Some("text_delta") => {
                            Some(Event::TextDelta(delta.text.unwrap_or_default()))
                        }
                        Some("input_json_delta") => {
                            if let Some(call) = self.tools.get_mut(&index)
                                && let Some(fragment) = delta.partial_json
                            {
                                call.arguments.push_str(&fragment);
                            }
                            None
                        }
                        _ => None,
                    })
            }
            Some("content_block_stop") => self.tools.remove(&index).map(Event::ToolCallDone),
            Some("message_delta") => {
                if let Some(reason) = frame
                    .delta
                    .and_then(|delta| delta.0.stop_reason)
                    .filter(|value| !value.is_empty())
                {
                    self.finish_reason = reason;
                }
                if let Some(WireObject(usage)) = frame.usage {
                    self.output_tokens = usage.output_tokens.unwrap_or_default();
                }
                None
            }
            Some("message_stop") => {
                self.finished = true;
                None
            }
            _ => None,
        };
        Ok(event.into_iter().collect())
    }

    fn is_finished(&self) -> bool {
        self.finished
    }

    fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
        self.finished.then_some((
            Vec::new(),
            TurnDone {
                finish_reason: self.finish_reason,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cached_input_tokens: 0,
            },
        ))
    }
}
```

- [x] **运行 GREEN**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked
git diff --check
```

预期七项 Anthropic 测试与现有 provider 回归通过，Clippy 和格式检查成功。确认 Cargo.lock 未变。

- [x] **提交 Task 2**

```sh
git add -- crates/arbitrate-llm/Cargo.toml crates/arbitrate-llm/src/lib.rs crates/arbitrate-llm/src/anthropic.rs crates/arbitrate-llm/src/anthropic/wire.rs crates/arbitrate-llm/src/anthropic/stream.rs crates/arbitrate-llm/tests/anthropic.rs
git commit -m "feat(llm): 支持 Anthropic Messages 流式接口"
```

### Task 3 实现 Gemini 流式适配器

**文件与接口**

- 新建 `crates/arbitrate-llm/src/gemini.rs`，负责请求投影、URL 构造和每个流各自的解码状态。
- 修改 `crates/arbitrate-llm/src/lib.rs`，增加私有 `mod gemini;` 与 `pub use gemini::{DEFAULT_GEMINI_BASE_URL, GeminiProvider};`。
- 新建 `crates/arbitrate-llm/tests/gemini.rs`，复用 `tests/support/mock_http.rs` 和 `tests/support/provider_messages.rs`。
- 提供 `GeminiProvider::new(base_url: &str, api_key: &str, use_system_proxy: bool) -> Result<Self, ProviderError>` 和 `Provider::name() == "Gemini"`。复用 Task 1 的 `sse::open`、`Decoder`、现有 `Transport` 与 `Provider`。默认基址常量为 `https://generativelanguage.googleapis.com`，调用者显式传入。
- 规格见 `../plans/m1-providers.md` 的 M1.2 和 §4。静态对照固定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 下的 `pkg/llm/provider/gemini/client.go`。

- [x] **先写回环 HTTP 的 RED 测试**

将下列 Rust 测试代码写入 `crates/arbitrate-llm/tests/gemini.rs`。fixture 使用回环地址和合成 key，异步等待使用 `timeout(WAIT, ...)`。

用共享 `sample_turn()` 的三条消息投影到 llm 请求视图，保留 role/content、工具调用字段和工具结果的 name/id。构造请求顺序为 system `s1`、样例 user、system `s2`、样例 assistant（加非空 text `查看`，并依次追加 arguments 为 `"{"`、`"[]"`、`"null"`、`""` 的调用 `invalid`、`array`、`null`、`empty`）、样例 tool、空 assistant。设置正数 `max_tokens = 12`，`session_id = "fixture-session"`，请求中包含两个工具定义，使用测试内的 `GOLDEN` 校验完整 JSON 结构。

让模型为 `"gemini-测?#%:"`。检查请求的 method 为 POST，路径为 `/gateway/v1beta/models/gemini-%E6%B5%8B%3F%23%25%3A:streamGenerateContent`。将记录路径拼到 `http://fixture.invalid` 并用 `reqwest::Url::parse`，断言 `query_pairs()` 解码后恰有 `("key", API_KEY)` 和 `("alt", "sse")` 两项。检查 `content-type: application/json`、共享自标识 User-Agent，并检查无 `authorization`、`x-goog-api-key`、`x-opencode-session`。空/负 token、无 system/tools 的表驱动请求应省略三个可选字段。空请求中的 `contents` 保留上游的 `null`。

主响应 fixture 将 `finishReason` 放在使用量更新以前，覆盖事件顺序、最后使用量和唯一终态。不同 `candidates` 和 `parts` 按输入顺序处理，一个 part 同时有 text 与 functionCall 时只发工具事件。另用暂停响应在 EOF 前确认没有终态。并发用例让 A 在 15 格普通事件容量上阻塞、B 完整处理自己的两次工具调用，再排空 A，验证两个响应的工具 ID 都是 `gemini_0`、`gemini_1`。各用例给整个暂停阶段设 3 秒期限，早于 fixture 的 5 秒自动放行。

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_llm::{
    ChatRequest, Event, GeminiProvider, Message, Provider, ProviderError, ToolCall, ToolDef,
    TurnDone,
};
use mock_http::{MockHttp, Reply};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(3);
const API_KEY: &str = "fixture&+=?#/% 密";

fn request() -> ChatRequest {
    ChatRequest {
        model: "gemini-fixture".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 0,
        session_id: String::new(),
    }
}

fn message(role: &str, content: &str) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        tool_calls: Vec::new(),
        tool_call_id: String::new(),
        tool_name: String::new(),
    }
}

fn provider(server: &MockHttp) -> GeminiProvider {
    GeminiProvider::new(&format!("http://{}/gateway/", server.addr), API_KEY, false).unwrap()
}

fn sse(chunks: &[&str]) -> Reply {
    Reply::Sse {
        chunks: chunks.iter().map(|chunk| (*chunk).into()).collect(),
        delay_ms: 0,
    }
}

async fn start(
    provider: &GeminiProvider,
    request: &ChatRequest,
    cancel: watch::Receiver<bool>,
) -> Result<mpsc::Receiver<Event>, ProviderError> {
    timeout(WAIT, provider.chat_stream(request, cancel))
        .await
        .expect("stream startup timed out")
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Option<Event> {
    timeout(WAIT, events.recv()).await.expect("stream stalled")
}

async fn assert_done(
    events: &mut mpsc::Receiver<Event>,
    finish_reason: &str,
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
) {
    let expected = TurnDone {
        finish_reason: finish_reason.into(),
        input_tokens,
        output_tokens,
        cached_input_tokens,
    };
    let event = next(events).await;
    assert!(
        matches!(&event, Some(Event::TurnDone(done)) if done == &expected),
        "{event:?}"
    );
}

const GOLDEN: &str = r#"{
  "contents": [
    {"role":"user","parts":[{"text":"资料"}]},
    {"role":"model","parts":[
      {"text":"查看"},
      {"functionCall":{"name":"read_file","args":{"path":"a"}}},
      {"functionCall":{"name":"invalid","args":{}}},
      {"functionCall":{"name":"array","args":{}}},
      {"functionCall":{"name":"null","args":{}}},
      {"functionCall":{"name":"empty","args":{}}}
    ]},
    {"role":"user","parts":[{"functionResponse":{"name":"read_file","response":{"content":"document text"}}}]},
    {"role":"model","parts":[{"text":""}]}
  ],
  "tools":[{"functionDeclarations":[
    {"name":"read_file","description":"Read a fixture","parameters":{"type":"object"}},
    {"name":"other","parameters":{"type":"object","additionalProperties":false}}
  ]}],
  "systemInstruction":{"parts":[{"text":"s1"},{"text":"s2"}]},
  "generationConfig":{"maxOutputTokens":12}
}"#;

const MIXED: &[&str] = &[
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hel\"},",
    "{\"text\":\"ignored\",\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a\"}}}]}},",
    "{\"content\":{\"parts\":[{\"text\":\"\"},{\"text\":\"lo\"}]},\"finishReason\":\"STOP\"}],",
    "\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2}}\n\n",
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"next\"}}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n",
    "data: {\"usageMetadata\":{\"promptTokenCount\":9,\"cachedContentTokenCount\":7}}\n\n",
];

async fn assert_mixed(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    assert!(matches!(next(events).await, Some(Event::TextDelta(s)) if s == "Hel"));
    match next(events).await {
        Some(Event::ToolCallDone(call)) => {
            assert_eq!(call.id, "gemini_0");
            assert_eq!(call.name, "read");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&call.arguments).unwrap(),
                serde_json::json!({"path": "a"})
            );
        }
        event => panic!("expected the read tool call, got {event:?}"),
    }
    assert!(matches!(next(events).await, Some(Event::TextDelta(s)) if s == "lo"));
    assert!(matches!(next(events).await, Some(Event::ToolCallDone(call))
        if call.id == "gemini_1" && call.name == "next" && call.arguments == "null"));
    assert_done(events, "tool_calls", 9, 0, 0).await;
    assert!(next(events).await.is_none());
}
#[tokio::test]
async fn gemini_request_matches_wire_fixture() {
    let server = MockHttp::start(vec![sse(MIXED), sse(MIXED)]);
    let provider = provider(&server);
    assert_eq!(provider.name(), "Gemini");
    let mut req = request();
    req.model = "gemini-测?#%:".into();
    req.max_tokens = 12;
    req.session_id = "fixture-session".into();

    let mut messages = provider_messages::sample_turn()
        .into_iter()
        .map(|item| Message {
            role: item.role,
            content: item.content,
            tool_calls: item
                .tool_calls
                .into_iter()
                .map(|call| ToolCall {
                    id: call.id,
                    name: call.name,
                    arguments: call.arguments,
                })
                .collect(),
            tool_call_id: item.tool_call_id,
            tool_name: item.name,
        })
        .collect::<Vec<_>>();
    messages[1].content = "查看".into();
    for (name, args) in [
        ("invalid", "{"),
        ("array", "[]"),
        ("null", "null"),
        ("empty", ""),
    ] {
        messages[1].tool_calls.push(ToolCall {
            id: "fixture-local-id".into(),
            name: name.into(),
            arguments: args.into(),
        });
    }
    messages.insert(0, message("system", "s1"));
    messages.insert(2, message("system", "s2"));
    messages.push(message("assistant", ""));
    req.messages = messages;
    req.tools = vec![
        ToolDef {
            name: "read_file".into(),
            description: "Read a fixture".into(),
            schema: json!({"type":"object"}),
        },
        ToolDef {
            name: "other".into(),
            description: String::new(),
            schema: json!({"type":"object","additionalProperties":false}),
        },
    ];
    let (_tx, rx) = watch::channel(false);
    let mut events = start(&provider, &req, rx).await.unwrap();
    assert_mixed(&mut events).await;
    let other_client =
        GeminiProvider::new(&format!("http://{}/gateway/", server.addr), API_KEY, false).unwrap();
    let (_other_tx, other_rx) = watch::channel(false);
    let mut events = start(&other_client, &req, other_rx).await.unwrap();
    assert_mixed(&mut events).await;

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
    let recorded = &requests[0];
    assert_eq!(recorded.method, "POST");
    let url = reqwest::Url::parse(&format!("http://fixture.invalid{}", recorded.path)).unwrap();
    assert_eq!(
        url.path(),
        "/gateway/v1beta/models/gemini-%E6%B5%8B%3F%23%25%3A:streamGenerateContent"
    );
    assert_eq!(
        url.query_pairs().into_owned().collect::<Vec<_>>(),
        [
            ("key".to_owned(), API_KEY.to_owned()),
            ("alt".to_owned(), "sse".to_owned())
        ]
    );
    let header = |name| {
        recorded
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
    };
    assert_eq!(header("content-type"), Some(b"application/json".as_slice()));
    let agent = arbitrate_llm::transport::user_agent(
        (!cfg!(debug_assertions)).then_some(env!("CARGO_PKG_VERSION")),
    );
    assert_eq!(header("user-agent"), Some(agent.as_bytes()));
    for name in ["authorization", "x-goog-api-key", "x-opencode-session"] {
        assert_eq!(header(name), None);
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&recorded.raw_body).unwrap(),
        serde_json::from_str::<Value>(GOLDEN).unwrap()
    );
}

fn release_pause(pause: &Arc<(Mutex<bool>, Condvar)>) {
    let (released, signal) = pause.as_ref();
    *released.lock().unwrap() = true;
    signal.notify_all();
}

const FIRST_TOOL: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"first\"}}]}}]}\n\n";
const SECOND_TOOL: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"second\"}}]}}]}\n\n";
const FILLER: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"queued\"}]}}]}\n\n";

async fn assert_tool(events: &mut mpsc::Receiver<Event>, id: &str, name: &str) {
    assert!(
        matches!(next(events).await, Some(Event::ToolCallDone(call))
            if call.id == id && call.name == name)
    );
}

#[tokio::test]
async fn gemini_interleaved_requests_have_independent_ids() {
    let pause = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![
        Reply::PausedSse {
            first: format!("{FIRST_TOOL}{}{SECOND_TOOL}", FILLER.repeat(16)),
            release: Arc::clone(&pause),
        },
        sse(&[FIRST_TOOL, SECOND_TOOL]),
    ]);
    let provider = provider(&server);
    let req = request();
    let (_tx_a, rx_a) = watch::channel(false);
    let (_tx_b, rx_b) = watch::channel(false);
    let mut a = timeout(WAIT, async {
        let mut a = start(&provider, &req, rx_a).await.unwrap();
        assert_tool(&mut a, "gemini_0", "first").await;

        // A has 16 unread fillers and only 15 ordinary slots.
        let mut b = start(&provider, &req, rx_b).await.unwrap();
        assert_tool(&mut b, "gemini_0", "first").await;
        assert_tool(&mut b, "gemini_1", "second").await;
        assert_done(&mut b, "tool_calls", 0, 0, 0).await;
        assert!(next(&mut b).await.is_none());

        for _ in 0..16 {
            assert!(matches!(next(&mut a).await, Some(Event::TextDelta(text)) if text == "queued"));
        }
        assert_tool(&mut a, "gemini_1", "second").await;
        release_pause(&pause);
        a
    })
    .await
    .expect("overlapping streams did not finish the paused phase");
    assert_done(&mut a, "tool_calls", 0, 0, 0).await;
    assert!(next(&mut a).await.is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

const FIRST: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n";

#[tokio::test]
async fn gemini_finish_reason_does_not_end_the_stream_before_eof() {
    let pause = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedSse {
        first: format!("{FIRST}{FILLER}"),
        release: Arc::clone(&pause),
    }]);
    let provider = provider(&server);
    let (_tx, rx) = watch::channel(false);
    let mut events = timeout(WAIT, async {
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "a"));
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "queued"));
        assert!(matches!(
            events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        release_pause(&pause);
        events
    })
    .await
    .expect("response did not reach the paused EOF");
    assert_done(&mut events, "length", 0, 0, 0).await;
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn gemini_clean_eof_maps_reason_and_omits_unused_request_fields() {
    for (chunks, reason, text, max_tokens) in [
        (vec![], "stop", false, 0),
        (
            vec!["data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}]}\n\n"],
            "stop",
            true,
            -1,
        ),
        (
            vec!["data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n"],
            "stop",
            false,
            0,
        ),
        (
            vec![
                FIRST,
                "data: {\"candidates\":[{\"finishReason\":\"\"}]}\n\n",
            ],
            "length",
            true,
            0,
        ),
        (
            vec!["data: {\"candidates\":[{\"finishReason\":\"SAFETY\"}]}\n\n"],
            "stop",
            false,
            0,
        ),
    ] {
        let server = MockHttp::start(vec![sse(&chunks)]);
        let provider =
            GeminiProvider::new(&format!("http://{}/gateway", server.addr), API_KEY, false)
                .unwrap();
        let mut req = request();
        req.max_tokens = max_tokens;
        let (_tx, rx) = watch::channel(false);
        let mut events = start(&provider, &req, rx).await.unwrap();
        if text {
            assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
        }
        assert_done(&mut events, reason, 0, 0, 0).await;
        assert!(next(&mut events).await.is_none());
        let requests = server.requests.lock().unwrap();
        assert!(requests[0].path.starts_with("/gateway/v1beta/models/"));
        assert_eq!(
            serde_json::from_str::<Value>(&requests[0].body).unwrap(),
            json!({"contents":null})
        );
    }
}

#[tokio::test]
async fn gemini_invalid_sse_ends_with_decode_error() {
    for bad_frame in [
        "data: {\"candidates\":!}\n\n",
        "data: [DONE]\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"args\":[]}}]}}]}\n\n",
        "data: {\"usageMetadata\":[]}\n\n",
        "data: {\"candidates\":[[]]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[[]]}}]}\n\n",
    ] {
        let server = MockHttp::start(vec![sse(&[FIRST, bad_frame])]);
        let provider = provider(&server);
        let (_tx, rx) = watch::channel(false);
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
        assert!(matches!(
            next(&mut events).await,
            Some(Event::ErrorEvent(ProviderError::Decode(_)))
        ));
        assert!(next(&mut events).await.is_none());
    }
}

#[tokio::test]
async fn gemini_ignores_null_candidate_and_part_entries() {
    let server = MockHttp::start(vec![sse(&[
        "data: null\n\n",
        "data: {\"candidates\":[null,{\"content\":{\"parts\":[null,{\"text\":\"a\"},null]}}]}\n\n",
    ])]);
    let provider = provider(&server);
    let (_tx, rx) = watch::channel(false);
    let mut events = start(&provider, &request(), rx).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "a"));
    assert_done(&mut events, "stop", 0, 0, 0).await;
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn gemini_truncation_ends_with_transport_error() {
    let server = MockHttp::start(vec![Reply::Truncated {
        status: 200,
        prefix: FIRST.as_bytes().to_vec(),
        missing: 3,
    }]);
    let provider = provider(&server);
    let (_tx, rx) = watch::channel(false);
    let mut events = start(&provider, &request(), rx).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
    match next(&mut events).await {
        Some(Event::ErrorEvent(error @ ProviderError::Transport(_))) => assert_redacted(&error),
        event => panic!("expected transport error, got {event:?}"),
    }
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn gemini_cancellation_ends_stream_and_disconnects() {
    for drop_sender in [false, true] {
        let (disconnected, socket) = std::sync::mpsc::channel();
        let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
            chunks: vec![FIRST.into()],
            body_sent: None,
            disconnected,
        }]);
        let provider = provider(&server);
        let (tx, rx) = watch::channel(false);
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
        if drop_sender {
            drop(tx);
        } else {
            tx.send(true).unwrap();
        }
        assert!(matches!(
            next(&mut events).await,
            Some(Event::ErrorEvent(ProviderError::Cancelled))
        ));
        assert!(next(&mut events).await.is_none());
        tokio::task::spawn_blocking(move || socket.recv_timeout(WAIT))
            .await
            .unwrap()
            .unwrap();
    }
}

fn assert_redacted(error: &ProviderError) {
    use std::error::Error;

    let mut fixture_url = reqwest::Url::parse("http://fixture.invalid").unwrap();
    fixture_url.query_pairs_mut().append_pair("key", API_KEY);
    let encoded_pair = fixture_url.query().unwrap();
    let mut current: Option<&dyn Error> = Some(error);
    while let Some(cause) = current {
        let rendered = format!("{cause} {cause:?}");
        assert!(!rendered.contains(API_KEY));
        assert!(!rendered.contains(encoded_pair.trim_start_matches("key=")));
        assert!(!rendered.contains(":streamGenerateContent?"));
        current = cause.source();
    }
}

#[tokio::test]
async fn gemini_sse_decode_error_redacts_reflected_query_credentials() {
    let mut fixture_url = reqwest::Url::parse("http://fixture.invalid").unwrap();
    fixture_url.query_pairs_mut().append_pair("key", API_KEY);
    let encoded_key = fixture_url.query().unwrap().strip_prefix("key=").unwrap();

    for reflected in [API_KEY, encoded_key] {
        let frame = format!(
            "data: {}\n\n",
            json!({"usageMetadata": {"promptTokenCount": reflected}})
        );
        let server = MockHttp::start(vec![sse(&[FIRST, &frame])]);
        let provider = provider(&server);
        let (_tx, rx) = watch::channel(false);
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "a"));
        match next(&mut events).await {
            Some(Event::ErrorEvent(error @ ProviderError::Decode(_))) => assert_redacted(&error),
            event => panic!("expected decode error, got {event:?}"),
        }
        assert!(next(&mut events).await.is_none());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn gemini_startup_errors_are_single_attempt_and_redacted() {
    for (reply, status) in [
        (
            Reply::Json {
                status: 403,
                body: API_KEY.into(),
            },
            Some(403),
        ),
        (
            Reply::Json {
                status: 429,
                body: API_KEY.into(),
            },
            Some(429),
        ),
        (
            Reply::Json {
                status: 503,
                body: API_KEY.into(),
            },
            Some(503),
        ),
        (Reply::Hangup, None),
    ] {
        let server = MockHttp::start(vec![reply]);
        let provider = provider(&server);
        let (_tx, rx) = watch::channel(false);
        let error = start(&provider, &request(), rx).await.unwrap_err();
        match status {
            Some(code) => {
                assert!(matches!(error, ProviderError::HttpStatus { status } if status == code))
            }
            None => assert!(matches!(error, ProviderError::Transport(_))),
        }
        assert_redacted(&error);
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn gemini_rejects_invalid_bases_and_models_before_http() {
    for base in [
        "http://fixture:fixture-secret@127.0.0.1/",
        "https://127.0.0.1/?key=fixture-secret",
        "https://127.0.0.1/#fixture-secret",
        "ftp://fixture-secret.invalid/",
    ] {
        let Err(error) = GeminiProvider::new(base, API_KEY, false) else {
            panic!("invalid base succeeded");
        };
        assert!(matches!(error, ProviderError::RequestConfig(_)));
        assert!(!format!("{error} {error:?}").contains("fixture-secret"));
    }

    let server = MockHttp::start(vec![]);
    let provider = provider(&server);
    for model in [
        "",
        " models",
        "models/gemini-fixture",
        "gemini\\fixture",
        "gemini\nfixture",
    ] {
        let mut req = request();
        req.model = model.into();
        let (_tx, rx) = watch::channel(false);
        let error = start(&provider, &req, rx).await.unwrap_err();
        assert!(
            matches!(&error, ProviderError::RequestConfig(reason) if reason == "invalid Gemini model ID")
        );
    }
    assert!(server.requests.lock().unwrap().is_empty());
}
```


- [x] **执行 RED**

```sh
cargo test -p arbitrate-llm --locked --test gemini
```

预期首次失败指向未导出的 `GeminiProvider`。

- [x] **实现请求投影和接线**

使用 `serde_json::{Map, Value, json}` 构造结构，保持数组顺序。请求 arguments 用 `serde_json::from_str::<Map<String, Value>>(&call.arguments).unwrap_or_default()`，覆盖语法错误、非对象和空值。兼容上游在空 system/user 文本处生成空 part 的表现，空 assistant 明确采用 M1.2 指定的 `{"text":""}`。工具结果逐条放入 user 内容，保留原始工具结果字符串。工具定义的 description 为空时省略，schema 已由 `ToolDef` 表达为 `Value`，按原值放入 `parameters`。不发送本地 call ID、session、领域附件、reasoning_content 或 predicted_next。

```rust
use reqwest::{Url, header::HeaderMap};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::sse::{self, WireObject};
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, Transport, TransportClient};
use crate::{ChatRequest, Event, Provider, ProviderError, ProviderFuture, ToolCall, TurnDone};

pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";

pub struct GeminiProvider {
    transport: Transport,
    api_key: String,
}

impl GeminiProvider {
    pub fn new(
        base_url: &str,
        api_key: &str,
        use_system_proxy: bool,
    ) -> Result<Self, ProviderError> {
        let invalid_base = || ProviderError::RequestConfig("invalid Gemini base URL".into());
        let base = Url::parse(base_url).map_err(|_| invalid_base())?;
        if !matches!(base.scheme(), "http" | "https")
            || !base.has_host()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(invalid_base());
        }
        let client = TransportClient::new(HeaderMap::new(), use_system_proxy)
            .map_err(ProviderError::transport)?;
        Ok(Self {
            transport: Transport::new(client, base, DEFAULT_REQUEST_TIMEOUT),
            api_key: api_key.into(),
        })
    }
}

fn encode(request: &ChatRequest) -> Result<Vec<u8>, ProviderError> {
    let mut systems = Vec::new();
    let mut contents = Vec::new();
    for message in &request.messages {
        let text_part = || {
            if message.content.is_empty() {
                json!({})
            } else {
                json!({"text": message.content})
            }
        };
        match message.role.as_str() {
            "system" => systems.push(text_part()),
            "tool" => contents.push(json!({"role": "user", "parts": [{
                "functionResponse": {
                    "name": message.tool_name,
                    "response": {"content": message.content}
                }
            }]})),
            "assistant" => {
                let mut parts = Vec::new();
                if !message.content.is_empty() {
                    parts.push(text_part());
                }
                for call in &message.tool_calls {
                    let args = serde_json::from_str::<Map<String, Value>>(&call.arguments)
                        .unwrap_or_default();
                    parts.push(json!({"functionCall": {"name": call.name, "args": args}}));
                }
                if parts.is_empty() {
                    parts.push(json!({"text": ""}));
                }
                contents.push(json!({"role": "model", "parts": parts}));
            }
            _ => contents.push(json!({"role": "user", "parts": [text_part()]})),
        }
    }

    let mut body = json!({"contents": (!contents.is_empty()).then_some(contents)});
    if !systems.is_empty() {
        body["systemInstruction"] = json!({"parts": systems});
    }
    if !request.tools.is_empty() {
        let declarations: Vec<_> = request
            .tools
            .iter()
            .map(|tool| {
                let mut declaration = json!({"name": tool.name, "parameters": tool.schema});
                if !tool.description.is_empty() {
                    declaration["description"] = json!(tool.description);
                }
                declaration
            })
            .collect();
        body["tools"] = json!([{"functionDeclarations": declarations}]);
    }
    if request.max_tokens > 0 {
        body["generationConfig"] = json!({"maxOutputTokens": request.max_tokens});
    }
    serde_json::to_vec(&body).map_err(ProviderError::Encode)
}
```

以下两个代码块继续写入同一个 `src/gemini.rs`。基址解析错误映射为固定 `RequestConfig("invalid Gemini base URL".into())`。接受有 host 的 HTTP(S) 基址，拒绝 username/password/query/fragment。用 `Transport::new(TransportClient::new(HeaderMap::new(), use_system_proxy).map_err(ProviderError::transport)?, base, DEFAULT_REQUEST_TIMEOUT)` 初始化，保存 transport 和 api_key，请求到达共享传输后沿用单次尝试、禁重定向和 300 秒超时。模型视为裸模型 ID，拒绝首尾空白、空 ID、控制字符、斜杠及反斜杠。其他字符按 UTF-8 字节做单层百分号编码，保留 ASCII unreserved 集合和固定的动作分隔符。错误消息使用固定描述，避免把模型、基址或 key 拼入错误。未额外校验 key 内容，原值按 query 参数独立编码。

```rust
fn target_path(model: &str) -> Result<String, ProviderError> {
    use std::fmt::Write;

    if model.is_empty()
        || model.trim() != model
        || model.contains(['/', '\\'])
        || model.chars().any(char::is_control)
    {
        return Err(ProviderError::RequestConfig(
            "invalid Gemini model ID".into(),
        ));
    }

    let mut path = String::from("v1beta/models/");
    for byte in model.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            path.push(char::from(byte));
        } else {
            write!(path, "%{byte:02X}").expect("writing into String cannot fail");
        }
    }
    path.push_str(":streamGenerateContent");
    Ok(path)
}

impl Provider for GeminiProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() || cancel.has_changed().is_err() {
                return Err(ProviderError::Cancelled);
            }
            let builder = self
                .transport
                .request(reqwest::Method::POST, &target_path(&request.model)?)
                .map_err(ProviderError::RequestConfig)?
                .query(&[("key", self.api_key.as_str()), ("alt", "sse")])
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(encode(request)?);
            sse::open(builder, cancel, GeminiDecoder::default()).await
        })
    }

    fn name(&self) -> &str {
        "Gemini"
    }
}
```

- [x] **实现每次请求独立的解码器**

下列 wire DTO 使用 `serde::Deserialize` 的 camelCase 映射。列表、content、text、finish reason 缺失或为 JSON null 时按上游零值处理。工具 arguments 接受对象，null 与缺失输出字符串 `"null"`。忽略未知字段。最近一个 `usageMetadata` 对象整体替换前值，缺少的计数字段用零。缓存 token 按统一接口填 0。Task 1 的 `WireObject` 约束各层 JSON 形状。顶层 JSON null 视为空 chunk，跳过 candidates 或 parts 内的 null 元素。非对象、非 null 元素仍返回解码错误。Gemini 在干净 EOF 收尾，候选 finish reason 仅更新状态。解码错误、读取失败或取消由共享层交付对应的终止错误。Gemini 的 JSON 解码错误保留 `ProviderError::Decode`，安全诊断只含错误类别和原始行列。丢弃原错误，避免任何响应回显经 `Display`、`Debug` 或错误链泄露查询凭据。固定的 Go 实现未检查 `scanner.Err()`，Rust 明确区分干净 EOF 与读取失败。

```rust
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    candidates: Option<Vec<Option<WireObject<Candidate>>>>,
    usage_metadata: Option<WireObject<Usage>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    content: Option<WireObject<Content>>,
    finish_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct Content {
    parts: Option<Vec<Option<WireObject<Part>>>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    text: Option<String>,
    function_call: Option<WireObject<FunctionCall>>,
}

#[derive(serde::Deserialize)]
struct FunctionCall {
    name: Option<String>,
    args: Option<Map<String, Value>>,
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    prompt_token_count: Option<i64>,
    candidates_token_count: Option<i64>,
}

#[derive(Default)]
struct GeminiDecoder {
    usage: Usage,
    finish_reason: String,
    next_call: usize,
}

fn decode_error(error: serde_json::Error) -> ProviderError {
    let safe = <serde_json::Error as serde::de::Error>::custom(format_args!(
        "invalid Gemini SSE JSON ({:?}) at line {} column {}",
        error.classify(),
        error.line(),
        error.column()
    ));
    ProviderError::Decode(safe)
}

impl sse::Decoder for GeminiDecoder {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
        let Some(WireObject(chunk)) = serde_json::from_str::<Option<WireObject<Chunk>>>(payload)
            .map_err(decode_error)?
        else {
            return Ok(Vec::new());
        };
        if let Some(WireObject(usage)) = chunk.usage_metadata {
            self.usage = usage;
        }
        let mut events = Vec::new();
        for WireObject(candidate) in chunk.candidates.unwrap_or_default().into_iter().flatten() {
            if let Some(reason) = candidate.finish_reason.filter(|reason| !reason.is_empty()) {
                self.finish_reason = reason;
            }
            let parts = candidate
                .content
                .and_then(|WireObject(content)| content.parts);
            for WireObject(part) in parts.unwrap_or_default().into_iter().flatten() {
                if let Some(WireObject(call)) = part.function_call {
                    let arguments =
                        serde_json::to_string(&call.args).map_err(ProviderError::Encode)?;
                    events.push(Event::ToolCallDone(ToolCall {
                        id: format!("gemini_{}", self.next_call),
                        name: call.name.unwrap_or_default(),
                        arguments,
                    }));
                    self.next_call += 1;
                } else if let Some(text) = part.text.filter(|text| !text.is_empty()) {
                    events.push(Event::TextDelta(text));
                }
            }
        }
        Ok(events)
    }

    fn is_finished(&self) -> bool {
        false
    }

    fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
        let finish_reason = if self.next_call > 0 {
            "tool_calls"
        } else if self.finish_reason == "MAX_TOKENS" {
            "length"
        } else {
            "stop"
        };
        Some((
            Vec::new(),
            TurnDone {
                finish_reason: finish_reason.into(),
                input_tokens: self.usage.prompt_token_count.unwrap_or(0),
                output_tokens: self.usage.candidates_token_count.unwrap_or(0),
                cached_input_tokens: 0,
            },
        ))
    }
}
```

- [x] **执行 GREEN 和 crate 回归**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked
git diff --check
```

确认 Gemini 的测试全通过，既有 OpenAI、Compatible 和 Anthropic 测试继续通过。记录平台、命令结果和实现提交 SHA，按总计划的集成门禁执行。

- [x] **提交 Gemini 实现**

```sh
git add -- crates/arbitrate-llm/src/lib.rs crates/arbitrate-llm/src/gemini.rs crates/arbitrate-llm/tests/gemini.rs
git commit -m "feat(llm): 实现 Gemini 流式适配器"
```

### Task 4 验收与归档

**文件**　`docs/superpowers/plans/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md`、`docs/m1-provider-contract.md`、归档快照 `docs/archive/m1-llm-batch-e-anthropic-gemini/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md`。

- [x] **在最终实现提交上运行本地门禁**

在同一个 shell 会话记录已提交的实现 SHA。工作区和暂存区均需干净，允许保留待归档的未跟踪计划文档。任何命令失败时先处理失败，再从此步骤重验。

```sh
set -e
BASE=6e5cefe3c6d1aedacb4803dd82265a696de724b2
FEATURE_BRANCH=feat/m1-llm-batch-e-anthropic-gemini
PLAN_PATH=docs/superpowers/plans/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md
test "$(git branch --show-current)" = "$FEATURE_BRANCH"
git diff --quiet
git diff --cached --quiet
test -z "$(git ls-files --others --exclude-standard -- . ":(exclude,top)$PLAN_PATH")"
IMPLEMENTATION_SHA=$(git rev-parse HEAD)
git merge-base --is-ancestor "$BASE" "$IMPLEMENTATION_SHA"
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
git diff --check "$BASE" "$IMPLEMENTATION_SHA"
git diff --exit-code "$BASE" "$IMPLEMENTATION_SHA" -- Cargo.lock assets ':(glob)**/Cargo.toml' ':(exclude,top)crates/arbitrate-llm/Cargo.toml'
git diff "$BASE" "$IMPLEMENTATION_SHA" -- crates/arbitrate-llm/Cargo.toml
printf '%s\n' "$IMPLEMENTATION_SHA"
```

预期工作区测试全部通过，允许既有两个显式生成器测试忽略。工作区测试中的依赖图门禁覆盖 llm、deepseek 隔离。`arbitrate-llm/Cargo.toml` 的唯一差异是给现有 serde_json 启用 `raw_value`。核对实现 SHA 包含三个实现任务的提交，并记录实际工具链、目标和测试统计。

- [x] **推送实现并核对同一 SHA 的原生 CI**

沿用本地门禁记录的变量，将通过验证的提交精确推送到功能分支。

```sh
test "$(git branch --show-current)" = "$FEATURE_BRANCH"
test "$(git rev-parse HEAD)" = "$IMPLEMENTATION_SHA"
git diff --quiet
git diff --cached --quiet
test -z "$(git ls-files --others --exclude-standard -- . ":(exclude,top)$PLAN_PATH")"
git push origin "$IMPLEMENTATION_SHA:refs/heads/$FEATURE_BRANCH"
gh run list --repo bluetoblack9/JueHArbitrate --workflow ci.yml --event push --commit "$IMPLEMENTATION_SHA" --json databaseId,headSha,status,conclusion,url --jq '.[] | {databaseId, headSha, status, conclusion, url}'
```

首次查询为空时，等待 GitHub 创建 run 后按同一 SHA 重查。取与实现 SHA 相等的 push run ID，设为 `RUN_ID` 后等待该 run 完成。

```sh
gh run watch "$RUN_ID" --repo bluetoblack9/JueHArbitrate --exit-status
gh run view "$RUN_ID" --repo bluetoblack9/JueHArbitrate --json headSha,jobs --jq '{headSha, jobs: [.jobs[] | {name, status, conclusion, url, steps: [.steps[] | {name, conclusion}]}]}'
```

验收要求 `test (ubuntu-latest)`、`test (macos-latest)`、`test (windows-latest)` 均为 `completed / success`。检查 Linux job 的依赖审计和 musl 检查、Windows job 的原生构建步骤各为 success。若修复后出现新实现 SHA，重新运行本地门禁并等待新 SHA 的同一组原生检查。

- [x] **回写计划、契约和验收快照**

在当前计划勾选实际完成的实现、验证和三平台步骤。在 `docs/m1-provider-contract.md` 的批 E 首段验收之后添加「M1.2 批 E 第二段验收」，记录基线、实现 SHA、本地工具链及结果、三平台 job 链接和四个 Provider 的回归测试。以测试结果登记以下实现契约。

| 范围 | 验收记录 |
| --- | --- |
| 通用流 | OpenAI/Compatible 回归证据。有界 SSE 分帧、单次 HTTP、URL 脱敏、取消、背压和接收器弃用语义，保留静默 EOF 收尾时取消优先的测试结果 |
| Anthropic | 请求数组及 tool result 分组、正数预算、`raw_value` 与工具参数保真测试、tool block stop 顺序、原始 stop reason、缓存计数 0、提前干净 EOF 的静默关闭 |
| Gemini | 查询凭据的编码与脱敏，覆盖 HTTP、传输错误及 SSE 反射。记录并发重叠时的独立工具 ID、使用量及结束原因、暂停 EOF 和正文截断的终态 |
| 偏差 | 点名登记 Anthropic 空历史 `messages: []`、正数预算前置校验，Gemini 空 assistant 文本、截断归 ErrorEvent，以及 HTTP 状态和 Gemini 解码诊断的脱敏做法。OpenCode 线上计费资格仍单独记录 |

在已通过原生 CI 的实现 SHA 上创建归档文档提交。快照记录截至创建 PR 前的验收结果，PR 的检查和合并结果记在对应 PR。复制后比较两个计划副本。

```sh
test "$(git rev-parse HEAD)" = "$IMPLEMENTATION_SHA"
mkdir -p docs/archive/m1-llm-batch-e-anthropic-gemini
cp docs/superpowers/plans/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md docs/archive/m1-llm-batch-e-anthropic-gemini/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md
cmp docs/superpowers/plans/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md docs/archive/m1-llm-batch-e-anthropic-gemini/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md
git add docs/m1-provider-contract.md docs/superpowers/plans/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md docs/archive/m1-llm-batch-e-anthropic-gemini/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md
git diff --cached --check
git commit -m "docs(llm): 归档批 E 第二段实现与三平台验收"
git push -u origin "$FEATURE_BRANCH"
```

- [ ] **发起并集成 PR**

按 [项目 GitHub 集成流程](../../../AGENTS.md) 创建目标为 `main` 的 PR，PR 正文给出实现 SHA、归档链接和实测结果。使用 `gh pr view` 和 `gh pr checks` 核对最新 head、目标分支、检查结论和评审。通过后在 GitHub 使用 merge commit 保留验收引用的实现 SHA。合并后切回 `main`，执行 `git pull --ff-only origin main`，用 `git merge-base --is-ancestor feat/m1-llm-batch-e-anthropic-gemini main` 核实分支尖端已进入历史，再用 `git branch -d feat/m1-llm-batch-e-anthropic-gemini` 清理本地分支。

## 验收记录

- **执行基线**：`6e5cefe3c6d1aedacb4803dd82265a696de724b2`
- **实现提交 SHA**：`92db3bcdede862e2e56d6f58fcc7b0bbfc2acab7`（包含 `31cb4cf`、`dbabc04`、`8db62a2` 及 PR 复评修复 `92db3bc`：处理 Anthropic `type: "error"` 显式错误帧并共享 `sse::decode_error` 脱敏诊断）
- **本地验证**：macOS `aarch64-apple-darwin`，Rust `1.90.0 (1159e78c4 2025-09-14)`；`cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo build --workspace --locked` 通过；`cargo test --workspace --locked` 455 通过、0 失败、2 项既有显式生成器用例忽略（`arbitrate-llm` 56 通过，其中 `anthropic` 9 项）；`Cargo.lock`、`assets` 及其他 `Cargo.toml` 无差异，`crates/arbitrate-llm/Cargo.toml` 仅对 `serde_json` 启用 `raw_value`。
- **三平台原生 CI**（[Run 46807120983](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983)，`headSha = 92db3bcdede862e2e56d6f58fcc7b0bbfc2acab7`）：
  - `test (ubuntu-latest)`：`completed / success`（含 `cargo-deny` 依赖审计与 `musl` 检查）— [job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983/job/143207829950)
  - `test (macos-latest)`：`completed / success` — [job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983/job/143207829398)
  - `test (windows-latest)`：`completed / success`（含 `Windows build`）— [job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983/job/143207829764)
