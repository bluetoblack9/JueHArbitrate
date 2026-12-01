# M1.2 批 E 第一段 Provider 接口、OpenAI 与 Compatible 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** 交付可供 M2 动态分发的流式 Provider 接口，并以 OpenAI Chat Completions 和 Compatible 跑通请求、事件及失败终态。

**Architecture:** `arbitrate-llm` 独立拥有通用请求视图和 OpenAI wire 类型。OpenAI 复用 M1.0 的 `Transport`，以 Tokio 通道交付流事件。Compatible 委托同一 OpenAI 实例，保留调用方传入的显示名称。

**Tech Stack:** Rust 1.90.0、edition 2024、锁定的 reqwest/rustls、Tokio、工作区已有 Serde 和 serde_json。

## 全局约束

- 执行基线 `efa5d5238a31fea7c6404079131f86175887c3f4`（批 D 的 PR #5 合并提交），功能分支 `feat/m1-llm-batch-e-openai`。阶段规格见工作区父级 `plans/m1-providers.md` 的 M1.2、M1.4 与接口契约，已有 Rust 契约见 [M1 Provider 契约](../../m1-provider-contract.md)。锁定上游 `cb27b90d2979f5f840526100b28ade586d034df9` 仅静态参照 `pkg/llm`。使用 Rust 回环 fixture 和合成凭据验证。
- 本段交付接口、OpenAI 和 Compatible。批 E 后续段交付 Anthropic 和 Gemini，批 F 交付 OpenCode 目录。M2 负责选择 endpoint 和 session、从 core 历史投影到 LLM 请求视图、计费以及真正的 consumer 接线。
- `arbitrate-llm` 的唯一工作区 crate 依赖仍是 core。独立实现通用 wire 和 SSE，不调用 `arbitrate-deepseek`。只新增工作区已锁定的 Serde 两项直接依赖，本段不升级版本。保留冻结资产。
- 每条通用流有四类事件，只有正常结束产生 `TurnDone`。开流失败直接返回 `ProviderError`。开流后致命失败或取消以 `ErrorEvent` 结尾，之后释放响应并关闭发送端。已排队事件按顺序可读。接收者弃用流时释放连接。Anthropic 的无 `message_stop` 静默 EOF 由后续计划实现。
- OpenAI 系兼容端点按完整 URL POST，始终 `stream=true` 和 `stream_options.include_usage=true`，`max_tokens=0` 时省略。仅 OpenAI 系消费 `session_id`，空值无出站头。继续使用 M1.0 自标识 UA，线上 OpenCode 计费资格在 M1.4 单列。
- `TransportClient` 统一执行单次请求策略，适用于当前 OpenAI 系及将来使用它的其他适配器和批 F 目录请求。禁用 reqwest 内部重试和自动重定向，3xx 交给调用方按非 2xx 处理。批 F 仍负责自身的错误正文契约。OpenAI 的 HTTP 拒绝携带状态码，错误正文省略服务端响应内容。reqwest 错误须经去 URL 包装。
- 按任务顺序观察 RED、落实实现并运行 GREEN。实际 HTTP 测试复用 `tests/support/mock_http.rs`。固定容量 16；队列为终态预留 1 个位置，因此最多积压 15 个非终态事件。取消优先于继续读取或发送，以免背压阻塞连接释放。

## 文件分工

| 任务 | 实现文件 | 验证文件 |
| --- | --- | --- |
| 1. 通用接口 | `crates/arbitrate-llm/src/provider.rs`、`src/lib.rs`、crate 清单、根锁文件 | `crates/arbitrate-llm/tests/provider_interface.rs` |
| 2. OpenAI | `crates/arbitrate-llm/src/openai.rs`、`src/openai/wire.rs`、`src/openai/stream.rs`、`src/transport.rs`、`src/lib.rs` | `crates/arbitrate-llm/tests/openai.rs`；OpenAI wire 与分帧的定向单测放对应模块 |
| 3. Compatible | `crates/arbitrate-llm/src/compatible.rs`、`src/lib.rs` | `crates/arbitrate-llm/tests/compatible.rs` |

下文各任务内的 `src/` 和 `tests/` 路径均以 `crates/arbitrate-llm/` 为根。运行命令以仓库根为当前目录。

### 任务 1　定义通用 Provider 接口和流事件

**文件**

- 新增 `crates/arbitrate-llm/src/provider.rs`，定义 Provider trait、请求、消息、工具、事件和错误。
- 修改 `crates/arbitrate-llm/src/lib.rs`，公开模块及其类型。
- 修改 `crates/arbitrate-llm/Cargo.toml` 和 `Cargo.lock`，记录对工作区现有 Serde 依赖的直接引用。
- 新增 `crates/arbitrate-llm/tests/provider_interface.rs`，从 crate 外使用 trait 对象。

**接口**

输入是调用方提供的 `&ChatRequest` 和 `watch::Receiver<bool>`。输出是可用于 `&dyn Provider` 的 `ProviderFuture<'a>`。启动失败通过返回值交付，流启动后的终态通过接收器交付。正常终态发送 `TurnDone`，运行中发生的致命错误通过 `ErrorEvent` 交付，随后关闭发送端。调用方通过 watch 发送 `true` 触发取消；最后一个 watch sender 关闭同样视为取消。调用方在活跃请求期间保留 sender。丢弃流接收器表示停止订阅，适配器应终止后台读取。任务 2 和任务 3 使用同一组通用类型。领域历史到通用消息的投影由 M2 实现。

- [x] **添加跨 crate 合约测试**

在 `crates/arbitrate-llm/tests/provider_interface.rs` 写入以下测试。替身使用请求借用生成文本，并通过真实 Tokio channel 交付有序事件。测试还覆盖启动前已取消的错误路径。

```rust
use arbitrate_llm::{ChatRequest, Event, Provider, ProviderError, ProviderFuture, TurnDone};
use tokio::sync::{mpsc, watch};

struct StubProvider;

impl Provider for StubProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() {
                return Err(ProviderError::Cancelled);
            }

            let (sender, receiver) = mpsc::channel(2);
            sender.send(Event::TextDelta(request.model.clone())).await.unwrap();
            sender
                .send(Event::TurnDone(TurnDone {
                    finish_reason: "stop".into(),
                    input_tokens: 7,
                    output_tokens: 2,
                    cached_input_tokens: 3,
                }))
                .await
                .unwrap();
            Ok(receiver)
        })
    }

    fn name(&self) -> &str {
        "stub"
    }
}

#[tokio::test]
async fn dyn_provider_exposes_stream_and_startup_error() {
    let provider: &dyn Provider = &StubProvider;
    let request = ChatRequest {
        model: "fixture-model".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 0,
        session_id: String::new(),
    };
    let (cancel, signal) = watch::channel(false);

    assert_eq!(provider.name(), "stub");
    let mut events = provider.chat_stream(&request, signal.clone()).await.unwrap();
    assert!(matches!(
        events.recv().await,
        Some(Event::TextDelta(text)) if text == "fixture-model"
    ));
    assert!(matches!(
        events.recv().await,
        Some(Event::TurnDone(TurnDone {
            finish_reason,
            input_tokens: 7,
            output_tokens: 2,
            cached_input_tokens: 3,
        })) if finish_reason == "stop"
    ));
    assert!(events.recv().await.is_none());

    cancel.send(true).unwrap();
    assert!(matches!(
        provider.chat_stream(&request, signal).await,
        Err(ProviderError::Cancelled)
    ));
}
```

- [x] **确认测试因接口尚未公开而失败**

运行 `cargo test -p arbitrate-llm --locked --test provider_interface`。预期编译报错为 `arbitrate_llm` 根模块缺少测试导入的接口类型。

- [x] **添加公开接口和直接依赖**

在 `crates/arbitrate-llm/Cargo.toml` 的 `[dependencies]` 中将以下两项插入 `reqwest` 和 `tokio` 之间。将 `Cargo.lock` 中 `name = "arbitrate-llm"` 的包块依赖数组在 `"reqwest"` 和 `"tokio"` 之间加入 `"serde",` 和 `"serde_json",`。两者已由工作区解析。运行 `cargo check -p arbitrate-llm --locked` 检查锁文件一致性，再用 `git diff -- Cargo.lock` 确认锁文件只新增这两行。

```toml
serde = { workspace = true }
serde_json = { workspace = true }
```

在 `crates/arbitrate-llm/src/provider.rs` 添加接口。工具参数保留上游返回的原始字符串。工具 schema 使用 JSON 值。会话 ID 由适配器读取，空值表示缺省。错误开始于配置、JSON 编解码、HTTP 状态或流处理边界。适配器构造传输错误时统一调用 `ProviderError::transport`，清除底层 reqwest 错误携带的 URL。HTTP 状态错误只保留状态码。

```rust
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::Value;
use tokio::sync::{mpsc, watch};

pub type ProviderFuture<'a> =
    Pin<Box<dyn Future<Output = Result<mpsc::Receiver<Event>, ProviderError>> + Send + 'a>>;

pub trait Provider: Send + Sync {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a>;

    fn name(&self) -> &str;
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    pub max_tokens: i64,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: String,
    pub tool_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug)]
pub enum Event {
    TextDelta(String),
    ToolCallDone(ToolCall),
    TurnDone(TurnDone),
    ErrorEvent(ProviderError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnDone {
    pub finish_reason: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Zero means that the provider supplied no usable cache detail.
    pub cached_input_tokens: i64,
}

#[derive(Debug)]
pub enum ProviderError {
    RequestConfig(String),
    Encode(serde_json::Error),
    Transport(reqwest::Error),
    HttpStatus { status: u16 },
    Decode(serde_json::Error),
    InvalidStream(&'static str),
    Cancelled,
}

impl ProviderError {
    pub fn transport(error: reqwest::Error) -> Self {
        Self::Transport(error.without_url())
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestConfig(reason) => write!(formatter, "invalid provider configuration: {reason}"),
            Self::Encode(error) => write!(formatter, "failed to encode provider request: {error}"),
            Self::Transport(error) => write!(formatter, "provider transport failed: {error}"),
            Self::HttpStatus { status } => write!(formatter, "provider returned HTTP status {status}"),
            Self::Decode(error) => write!(formatter, "failed to decode provider response: {error}"),
            Self::InvalidStream(reason) => write!(formatter, "invalid provider stream: {reason}"),
            Self::Cancelled => formatter.write_str("provider request cancelled"),
        }
    }
}

impl Error for ProviderError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Encode(error) | Self::Decode(error) => Some(error),
            Self::Transport(error) => Some(error),
            _ => None,
        }
    }
}
```

更新 `crates/arbitrate-llm/src/lib.rs`，使适配器和调用方都可直接使用通用类型。

```rust
//! Provider interfaces, adapters, and shared HTTP transport.

pub mod provider;
pub mod transport;

pub use provider::{
    ChatRequest, Event, Message, Provider, ProviderError, ProviderFuture, ToolCall, ToolDef, TurnDone,
};
```

- [x] **格式化并复跑接口测试与 crate 测试**

运行 `cargo fmt --all`、`cargo fmt --check --all`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo test -p arbitrate-llm --locked --test provider_interface` 和 `cargo test -p arbitrate-llm --locked --test http_fixture`。预期接口测试与已有 HTTP fixture 通过，Clippy 无警告。

- [x] **提交接口层**

```sh
git add Cargo.lock crates/arbitrate-llm/Cargo.toml crates/arbitrate-llm/src/lib.rs crates/arbitrate-llm/src/provider.rs crates/arbitrate-llm/tests/provider_interface.rs
git commit -m "feat(llm): 定义通用流式 Provider 接口"
```

### 任务 2　OpenAI 请求与 SSE

**接口**：crate 根重导出 `OpenAiProvider`。`OpenAiProvider::new(api_key: String) -> Result<Self, ProviderError>` 使用默认完整地址 `https://api.openai.com/v1/chat/completions`、现有默认超时和支持系统代理的 `TransportClient`。`OpenAiProvider::with_options(api_key: String, endpoint: Url, client: TransportClient, timeout: Duration) -> Result<Self, ProviderError>` 接收自定义完整地址，保留路径和 query，拒绝非 HTTP(S) 地址、URL 用户信息和 fragment。兼容端点常量或优先级仍由 M2 配置。`name()` 返回 `"OpenAI"`。

- [x] **写请求红测。** 在 `tests/openai.rs::request_wire_and_session_headers` 用 `MockHttp::start` 和无代理的 `TransportClient::new`。实际请求路径为 `/gateway/custom?api-version=fixture`，注入 `x-opencode-session: inherited` 和另一个默认头。分别用 `session_id=""` 和 `"session-fixture"` 发请求，检查 session 缺席与唯一值，且普通默认头保留、认证为合成 Bearer、自标识 UA 符合 debug/release。两个请求只改变 `session_id`，断言原始 body 完全相同。构造有工具调用的 assistant 时给输入正文填入非空文本，确认线上仍为 `null`。给一个非 assistant 消息填入哨兵工具调用，确认其 wire 对象没有 `tool_calls`。用 `Recorded.raw_body` 解析并断言以下请求形状。用 `max_tokens=0` 和正值覆盖省略和透传。空 tools 省略、空 messages 编码为 `[]`。另以 foo 非 HTTP scheme、带用户信息和带 fragment 的地址测试构造错误，断言错误文本无合成凭据或 query 内容。

```json
{
  "model": "fixture-model",
  "messages": [
    {"role":"system","content":"policy"},
    {"role":"user","content":"question"},
    {"role":"assistant","content":"plain answer"},
    {"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{\"q\":\"x\"}"}}]},
    {"role":"tool","content":"result","tool_call_id":"call-1","name":"lookup"}
  ],
  "tools": [
    {"type":"function","function":{"name":"lookup","description":"Fixture tool","parameters":{"properties":{"q":{"type":"string"}},"type":"object"}}}
  ],
  "stream": true,
  "stream_options": {"include_usage":true}
}
```

  钉死出站 DTO 字段序为 model、messages、max_tokens（适用时）、tools（适用时）、stream、stream_options，内层结构体按示例的键序声明。工具 schema 是 `serde_json::Value`，工作区未启用 `preserve_order`，嵌套对象键由当前 map 实现排序，故样例的 `parameters` 中 `properties` 在 `type` 之前。把上述 JSON 的紧凑序列作为独立的 Rust 字节常量，断言 `Recorded.raw_body` 精确相等；禁止用生产序列化器生成期望。该断言在独立进程重跑仍使用同一常量，同 session 重发也检查字节一致。Unicode 用 `&str::as_bytes()` 或 UTF-8 fixture。

  复用 `tests/support/provider_messages.rs::sample_turn()` 验证通用边界。测试夹具为样例用户正文追加已约定的两类不透传提示，下列 Rust 字符串是固定期望值。将原工具调用的 id/name/arguments 及工具结果 name/ID 映射为通用视图。断言用户正文精确为该字符串、工具调用及关联 ID 精确匹配，并比对消息对象键集合以排除结构化附件、reasoning、prediction 字段。检查原 core 历史和通用请求未被改动。真实投影由 M2 提供。

```rust
let expected_content = "资料\n\n[image: 2 张图片未透传 — 当前 provider 不支持图片输入]\n\n[file: 1 个文档未透传 — 当前 provider 不支持文件输入]";
```

- [x] **写流式事件红测。** 使用下列 SSE fixture，在 ASCII 边界拆分 JSON、混合 CRLF/LF、空 `data:`、注释、非 `data:` 行以及多个 chunk 在同一段的情况。期望 `TextDelta("甲")`、`TextDelta("乙")`、按索引 0、1 依次产生两次完整 `ToolCallDone`，分别为 `("call-1","lookup","{\"q\":1}")` 和 `("call-2","second","{}")`、`TurnDone{finish_reason:"length",input_tokens:10,output_tokens:3,cached_input_tokens:4}`、关闭。索引 3 因索引 2 缺失不发送。索引 1 先到，后续空 id/name 不能覆盖已收集的值。额外用无 finish 且无缓存详情的干净 EOF 验证结束原因为空字符串、缓存为 0。加一例 usage 更新不含缓存详情，验证旧的非零缓存被清成 0。fixture 的 SSE chunks 为 String，不能按字节拆开字符。定向分帧测试直接向与生产 pump 共用的组行函数依次传入 UTF-8 字符的前两个字节、余下字节和 LF，验证完整行编码正确。

```text
: heartbeat
data:

data: {"choices":[{"delta":{"content":"甲","tool_calls":[{"index":1,"id":"call-2","function":{"name":"second","arguments":"{}"}},{"index":0,"id":"old","function":{"name":"old","arguments":"{\"q\":"}},{"index":3,"id":"gap"}]}}]}

data: {"choices":[{"delta":{"content":"乙","tool_calls":[{"index":0,"id":"call-1","function":{"name":"lookup","arguments":"1}"}}]},"finish_reason":"length"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}

data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"","function":{"name":"","arguments":""}}]},"finish_reason":""},{"delta":{},"finish_reason":null}],"usage":{"prompt_tokens":10,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}}}

data: [DONE]

```

- [x] **写开流错误红测。** 在各自独立的回环服务上安排 `429 → 正常 SSE`、`503 → 正常 SSE`，分别断言开流返回对应 `HttpStatus`、恰好一请求。错误正文含合成凭据，断言错误显示只包含状态。重定向测试参考 `crates/arbitrate-deepseek/tests/chat.rs::builder_cannot_enable_redirects`，用一次性 TCP listener 回 307 和指向另一 MockHttp 的 Location，断言原始 307 和目标零请求。用两个独立的 `Reply::PausedHeaders` 场景验证注入超时与开流前主动取消。超时用例注入 1 秒的请求超时，外层等待最多 3 秒，早于夹具 5 秒的暂停门自动释放。超时地址带合成 query `?fixture_key=synthetic-secret`。断言 `Transport(err)`、`err.is_timeout()` 和 `err.url().is_none()`，并确认 `ProviderError` 的显示不含合成值。挂起开流的主动取消在 fixture 记录首个请求后触发，直接返回 `Cancelled`。两例都释放暂停门并核对一次请求。另测试预取消信号和启动前关闭 watch sender，均应返回 `Cancelled` 且回环服务收到零请求。429/503 只覆盖适配器层是否重发，307 只覆盖禁止跟随重定向。

- [x] **写 SSE 分帧与终态红测。** 用两份 wire 字节相同的响应分别覆盖干净 EOF 与 HTTP 正文截断。前缀为 `data: {"choices":[{"delta":{"content":"first"}}]}\n\ndata: {"choices":[{"delta":{"content":"tail"}}]}`，尾行没有 LF。干净 EOF 用 `Reply::Bytes { content_type: "text/event-stream", body }` 发送完整字节，期望 first、tail、TurnDone 后关闭。截断用 `Reply::Truncated` 发送相同字节并宣称额外 16 字节，期望 first、`ErrorEvent(Transport)` 后关闭，禁止 tail、TurnDone 和额外请求。另以 JSON 损坏的完整 SSE 行验证 `ErrorEvent(Decode)` 后立即关闭。用无 EOF 的 `Reply::SseUntilDisconnect` 将 first、`data: [DONE]\n\n` 和其后非法 data 行合成同一个短 HTTP chunk 发送，保持服务器连接等待客户端断开。避免服务器在客户端处理 DONE 后才尝试写另一个块。断言 first、TurnDone，然后关闭及服务器收到断开通知，验证收到 DONE 即终止。另用相同挂起夹具只发送 first，注入 1 秒的请求总超时，外层等待最多 3 秒。预期先收到 first，继而收到 `ErrorEvent(Transport(err))` 且 `err.is_timeout()`，之后关闭。断言请求数为 1。

  定向分帧测试用 `b':'` 加 ASCII 填充构造恰好 1 MiB 的合法注释行，另传 1 MiB + 1 字节且无 LF 的输入，验证越界无需等 LF。用带 CR 的边界再锁定 CR 计入原始长度。验证非 data 行即使含非 UTF-8 字节也跳过，data 行非法 UTF-8 产生 InvalidStream。测试带 Unicode 空白的 data payload、`data: null` 被忽略，顶层数组和嵌套位置数组为解码错误。

- [x] **写取消、弃用与背压红测。** 生命周期测试使用 `Reply::SseUntilDisconnect` 的 `body_sent`、`disconnected` 两个 `std::sync::mpsc` 通知。接收时将 `recv_timeout` 放在 `tokio::task::spawn_blocking` 中，禁止直接阻塞当前线程的 Tokio executor。watch 的发送端在未取消用例中一直保留。分别覆盖开流后主动取消、发送端 drop 和接收者 drop。用 `spawn_blocking` 等首段已发。首段为完整文本事件，测试在触发取消或 drop 前先通过接收器读到该事件，避免以 TCP 写入完成替代入队确认。主动取消或发送端 drop 后断言 `ErrorEvent(Cancelled)` 且关闭；接收者 drop 只验证服务器观察到断开。各次等待设 2 秒上限，早于夹具 5 秒的 socket 自身超时，并断言只发一次请求。

  背压测试把编号 0 至 31 的 32 条文本事件放进同一个短 HTTP chunk。实际测试先用 `tokio::time::timeout` 加短间隔轮询等待 `rx.len() == 15`，然后保持不消费，分别执行主动取消和接收者 drop。取消用例在等待服务器观察断开后才 drain，断言 TextDelta 0 至 14 按编号顺序可读，再有 ErrorEvent，随后关闭。接收者 drop 用例也在 15 条已入队时执行，断言服务器收到断开通知。这样可捕获等待 `tx.send` 且未监听取消或关闭的实现。服务器断开信号统一用下列测试 helper。同时针对生产发送 helper `send_data_event(&Sender<Event>, &mut watch::Receiver<bool>, Event) -> Result<bool, ProviderError>` 写定向测试。先锁定终态 permit 并填满 15 个普通位置，pin 一次额外发送，用有序 select 在立即就绪分支前先 poll 发送，确认它进入 Pending。随后取消并在有界等待内断言返回 `Err(Cancelled)`，接收器此时仍未 drain。该测试能捕获只在发送前检查一次取消状态的实现。

```rust
async fn wait_for_signal(signal: std::sync::mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || signal.recv_timeout(std::time::Duration::from_secs(2)))
        .await
        .expect("signal waiter task failed")
        .expect("fixture did not send the expected signal");
}
```

- [x] **运行 RED。** 执行 `cargo test -p arbitrate-llm --locked --lib --test openai`。缺少新接口可用签名相同的最小脚手架，保留至少一个请求或终态断言的行为失败。
- [x] **实现传输与请求映射。** `TransportClient::new` 的 reqwest builder 追加 `.retry(reqwest::retry::never()).redirect(reqwest::redirect::Policy::none())`，保留默认头和代理策略。原有 `http_fixture` 回归默认头、session 和路径等行为，新增 307 检查重定向策略。reqwest 协议层的重试禁用以 builder 设置为验收证据，HTTP/1.1 回环用例覆盖适配器层的发送次数。共享策略登记给批 F。注册 `mod openai;`，由 `src/lib.rs` 重导出 `OpenAiProvider`。`src/openai.rs` 使用 `mod wire;`、`mod stream;`，并定义这两个模块消费的私有接口 `wire::encode(&ChatRequest) -> Result<Vec<u8>, serde_json::Error>` 和 `stream::pump`。在 `src/openai/wire.rs` 定义私有 Serialize DTO。外层字段固定为 model、messages、可省 max_tokens、可省 tools、stream、stream_options。消息 `content: Option<&str>` 不加省略属性，assistant 有工具调用时用 None，否则用 Some；仅 tool 结果填写非空 tool_call_id/name。仅 assistant 序列化自身非空的 tool_calls，其他角色忽略该字段。工具调用的 type 固定字符串 `function`，def 的 parameters 借用 `serde_json::Value`。Serde 编码错误映射 `ProviderError::Encode`。

  `src/openai.rs` 保留 `endpoint: Url` 与 `Transport` 两个值。以 `Transport::new(client, endpoint.clone(), timeout)` 构造共享传输，使用独立 `endpoint` 字段调用 `openai_request`，避免目录化 URL 多一个斜杠。采用如下开流定义，cancel 所有权在开流成功后转给 pump。预取消或 watch sender 已关闭应得到 `Cancelled`。若 URL 校验失败，错误正文使用常量，避免显示含 query 的地址。

```rust
fn chat_stream<'a>(
    &'a self,
    request: &'a ChatRequest,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) -> ProviderFuture<'a> {
    Box::pin(async move {
        if *cancel.borrow() || cancel.has_changed().is_err() {
            return Err(ProviderError::Cancelled);
        }
        let body = wire::encode(request).map_err(ProviderError::Encode)?;
        let send = self
            .transport
            .openai_request(self.endpoint.clone(), &request.session_id)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .bearer_auth(&self.api_key)
            .body(body)
            .send();
        let response = tokio::select! {
            biased;
            _ = cancel.wait_for(|value| *value) => return Err(ProviderError::Cancelled),
            response = send => response.map_err(ProviderError::transport)?,
        };
        if !response.status().is_success() {
            return Err(ProviderError::HttpStatus { status: response.status().as_u16() });
        }
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let terminal = tx.clone().reserve_owned().await
            .map_err(|_| ProviderError::InvalidStream("event receiver closed during setup"))?;
        tokio::spawn(stream::pump(response, cancel, tx, terminal));
        Ok(rx)
    })
}
```

- [x] **实现 SSE 和事件机。** 在 `src/openai/stream.rs` 定义 `pump(response: reqwest::Response, cancel: watch::Receiver<bool>, tx: mpsc::Sender<Event>, terminal: mpsc::OwnedPermit<Event>)`。每次 `response.chunk()` 前，用 biased select 在 `tx.closed()`、`cancel.wait_for(|flag| *flag)` 与读之间选。文本和完整工具统一经 `send_data_event`，用 biased select 让 `cancel.wait_for` 优先于 `tx.send(event)`。发送成功返回 `Ok(true)`，接收端关闭返回 `Ok(false)` 并退出泵，取消返回 `Err(Cancelled)`。用容量已预留的 `terminal.send(...)` 完成终态，丢弃返回的 sender；正常事件与完成事件由同一任务发送。[DONE] 或干净 EOF 后，在发送终态前再次检查取消信号；若此时已经取消，发送终态错误。取消、读错误、解码失败或非法帧产生 ErrorEvent。发出终态后随即丢弃响应及所有 sender。接收者已关闭时直接丢弃响应和终态 permit。

```rust
async fn send_data_event(
    tx: &tokio::sync::mpsc::Sender<Event>,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
    event: Event,
) -> Result<bool, ProviderError> {
    tokio::select! {
        biased;
        _ = cancel.wait_for(|flag| *flag) => Err(ProviderError::Cancelled),
        result = tx.send(event) => Ok(result.is_ok()),
    }
}
```

  在私有分帧辅助函数中，每块用 `split_inclusive(|byte| *byte == b'\n')` 消费。截去尾 LF 后累加到单行缓冲，超过 1 MiB 立即返回 `InvalidStream`（CR 计入原始长度），无需缓存整次 SSE；遇 LF 或干净 EOF 后处理行，读错误时废弃残留。先匹配原始字节 `data:` 前缀，非 data 行跳过。仅 data payload 严格校验 UTF-8，然后以 `str::trim` 去掉 Unicode 空白。跳过空 payload，`[DONE]` 即止。每个非空 payload 独立解码，不拼接多条 data 行。开流使用 2xx 状态作为门槛。

  在 `src/openai/wire.rs` 定义私有 `WireObject<T>`，通过 Serde `deserialize_map` 和 `MapAccessDeserializer` 转给结构体，顶层、choice、delta、tool delta、function、usage 和 usage details 均经过该包装。顶层解成 `Option<WireObject<Chunk>>`，JSON null 视为空帧，与锁定参考一致。其余位置数组拒绝，未知字段忽略。使用 `Option` 表示字段可 null 或缺失，集合中的成员应是对象，集合内 null 归解码错误。专门用 `[]`、`{"choices":[[]]}`、`{"choices":[null]}` 验证解码错误。`choices` 缺省/null 为空，`delta.content` 只发非空字符串，`tool_calls` 可缺省/null，`index` 缺省/null 时为 0。使用有符号索引 `BTreeMap<i64, ToolCall>`，相同 index 追加 arguments，id/name 仅非空覆盖。usage 中 prompt/completion 和 cached_tokens 字段缺省/null 为 0，按最近一个有效 usage 对象整体替换。只有非空 finish_reason 更新终态。干净 EOF 和 `[DONE]` 共用收尾逻辑，从 0 连续 remove 工具索引，遇第一个空洞停止；发送这些工具后产生一次 TurnDone。不把无事件的空 OpenAI 流当作重试条件。

- [x] **验证与提交。** `cargo fmt --all` 后依次运行 `cargo fmt --check --all`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo test -p arbitrate-llm --locked --lib --test openai --test http_fixture`。另运行 `cargo test -p arbitrate-llm --locked --release --test openai request_wire_and_session_headers` 验证发布 UA 和固定字节夹具。全部通过后暂存本任务文件，提交 `feat(llm): 实现 OpenAI 流式适配器`。

### 任务 3　Compatible 委托

**接口**：crate 根重导出 `CompatibleProvider`。调用方用 OpenAI 的自定义端点构造器取得实例，再通过 `CompatibleProvider::new(name: String, inner: OpenAiProvider) -> Self` 设置显示名称。

- [x] **写红测。** 在 `tests/compatible.rs` 通过 `&dyn Provider` 使用名为 `"fixture-compatible"` 的实例。`MockHttp` 收到一次 `POST /gateway/chat?lane=test`，包括当次 session 和合成认证头。用 `data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}`、`data: [DONE]` 验证先 TextDelta 再 TurnDone 然后关闭。再以完整 503 验证直接返回 `HttpStatus { status: 503 }`。执行 `cargo test -p arbitrate-llm --locked --test compatible`，观察缺接口或行为断言失败。
- [x] **实现。** 在 `src/compatible.rs` 写入以下代码，并在 `src/lib.rs` 注册模块和重导出。所有请求、事件和错误走原 OpenAI 实例。

```rust
use tokio::sync::watch;

use crate::{ChatRequest, OpenAiProvider, Provider, ProviderFuture};

pub struct CompatibleProvider {
    name: String,
    inner: OpenAiProvider,
}

impl CompatibleProvider {
    pub fn new(name: String, inner: OpenAiProvider) -> Self {
        Self { name, inner }
    }
}

impl Provider for CompatibleProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        self.inner.chat_stream(request, cancel)
    }

    fn name(&self) -> &str {
        &self.name
    }
}
```

- [x] **验证与提交。** 运行 `cargo fmt --all`、`cargo fmt --check --all`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings` 和 `cargo test -p arbitrate-llm --locked --test compatible --test openai`。暂存 Compatible 的模块、注册和测试文件，提交 `feat(llm): 支持命名的 OpenAI 兼容端点`。

## 批次验收与归档

验收实现提交为 `0b26fdd0ca181d037011c021b315b57fdb4ad034`。本机 `aarch64-apple-darwin` 使用 Rust 1.90.0，工作区 433 项测试通过、0 项失败、2 项既有生成器用例忽略。格式检查、工作区和 llm 全目标严格 Clippy、锁定构建和依赖图检查通过。OpenAI 调试和发布构建均通过固定请求字节与 UA 检查。

Linux、macOS、Windows 原生 CI 通过。Linux 的 musl 和依赖审计通过，Windows 原生构建通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527/job/143088985897) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527/job/143088986546) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527/job/143088986513)

- [x] 运行 `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`cargo build --workspace --locked` 和 `git diff --check efa5d52`。确认依赖图双向隔离、根锁文件只新增 llm 的两个直接依赖条目，执行 `git diff --exit-code efa5d52 -- assets` 核对资产。
- [x] 推送功能分支后，用 `gh` 分别核对同一实现 SHA 的 Linux、macOS、Windows 原生 job，包含 Linux musl 和依赖审计及 Windows 原生构建。通过后更新 `docs/m1-provider-contract.md` 和归档快照 `docs/archive/m1-llm-batch-e-openai/2026-12-01-m1-plan6-llm-batch-e-openai.md`，写明 Rust 用例统计和实际 CI 链接，并登记共享传输禁重试与禁重定向、OpenAI HTTP 错误只保留状态、HTTP 正文截断、读错误和 1 MiB 原始行越界产生 ErrorEvent、data payload 严格 UTF-8 与集合 null 拒绝、15+1 有界终态，以及 M1.4 的线上资格状态。
- [ ] 按 [项目 GitHub 集成流程](../../../AGENTS.md) 在同一文档提交中暂存 `docs/m1-provider-contract.md`、当前 `docs/superpowers/plans/2026-12-01-m1-plan6-llm-batch-e-openai.md` 和归档快照。先推送归档提交，再创建面向 `main` 的 PR。核对 PR 当前 head 对应的检查全部通过、评审通过后在 GitHub 合并。使用 merge commit 保留证据引用的实现 SHA。合并后快进本地 `main`，确认实现和归档进入历史，再删除已合并的本地功能分支。
- [ ] 本段验收后，以同一通用 Provider 接口编写 Anthropic 和 Gemini 的执行计划。须锁定 Anthropic 的正数 max_tokens 与静默 EOF，Gemini 的 URL 错误脱敏与每次请求独立的合成 ID，并走相同 Rust 回环验收流程。
