# M1 计划 3 · M1.1 批 B DeepSeek 流式 Chat Implementation Plan

> **For agentic workers:** Use superpowers:executing-plans or superpowers:subagent-driven-development to implement this plan task by task. Steps use checkbox (`- [ ]`) syntax for tracking.

**目标**　交付可取消的 DeepSeek 流式 Chat。用 Rust 测试锁定请求准备、SSE 事件顺序、终态和两层独立重试预算。

**架构**　批 A 的 JSON 编码、HTTP 发送与端点重试保持共用。批 B 新增 wire chunk 映射和有界 SSE 读取器，由流泵负责按序投递事件、决定是否重开连接以及关闭接收端。

**技术栈**　Rust 1.90.0、edition 2024、现有 reqwest、serde/serde_json 和 Tokio。使用 reqwest 响应的 `chunk()` 和 Tokio `mpsc`、`watch`，无需新增依赖。

批 B 实现验收提交为 `4299425ed24c1ad9675481370bba0193903c3644`。本机 Rust 1.90.0 工作区测试通过 353 项，失败 0 项，忽略 2 项既有生成器测试。Linux、macOS、Windows 原生 CI 均通过，Windows 在同一提交上复跑通过。[三平台 CI](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45757410090) · [批 B 验收记录](../../m1-provider-contract.md#m11-批-b-验收)

## 全局约束

- 分支 `feat/m1-deepseek-batch-b` 基于已合入 M1.0 与批 A 的 `45a9b94`。开工前核对 `git merge-base --is-ancestor 45a9b94 HEAD`、`git status --short` 和 `cargo test --workspace --locked`。[批 A 验收与交接](../../m1-provider-contract.md#m11-批-a-验收)
- 以 M1 主计划（上一级工作区的 `plans/m1-providers.md`，§2 批 B、§4 行为偏差）及锁定上游提交 `cb27b90d2979f5f840526100b28ade586d034df9` 的 `pkg/deepseek/stream.go` 为静态参考。Go 代码仅供阅读，所有测试用 Rust、合成样例与本机回环地址。[上游定位](../../../UPSTREAM-REFERENCE.txt)
- 保持 DeepSeek 对本地 crate 的依赖为 `arbitrate-core`，锁文件保持原样。批 C 负责附件编码、上传和解析，批 D 负责 FIM、Search、ASR、TTS，M2 负责 agent/tool 接线，真实凭据验收归 M1.4。
- 每项行为先写 Rust 测试并看到预期失败。每个任务提交前执行 `cargo fmt --all`、`cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、任务专项测试和 `git diff --check`。所有命令从仓库根目录运行。
- 开发和归档提交保存在功能分支。实现提交推送并通过三平台 CI 后更新本计划与验收记录，提交并推送归档文档，再发起指向 GitHub `main` 的 PR。本地 `main` 使用 `git pull --ff-only origin main` 同步。

## 文件与任务顺序

| 任务 | 文件 | 产物 |
| --- | --- | --- |
| 1. 请求准备与流事件契约 | `crates/arbitrate-deepseek/src/{lib,stream,wire}.rs`，`crates/arbitrate-deepseek/tests/stream.rs` | 流式请求副本、公开事件类型、私有 chunk DTO |
| 2. 有界 SSE 读取 | `crates/arbitrate-deepseek/src/stream.rs` 单测 | 逐行解帧、结果和事件顺序、UTF-8 哨兵截断 |
| 3. 流式入口、两层重试和取消 | `crates/arbitrate-deepseek/src/{client,retry,stream,transport}.rs`，`crates/arbitrate-deepseek/tests/stream.rs`，`tests/support/mock_http.rs`（增补延迟首个正文分片和对端断开观测） | 公开 `Client::chat_stream`、HTTP 端到端验收 |
| 4. 验收与归档 | 本计划、`docs/m1-provider-contract.md`、`docs/archive/m1-deepseek-batch-b/` | 实施 SHA、三平台结果、M2 和批 C/D 的接口交接 |

### Task 1 · 请求准备、chunk 与事件契约

- [x] 新建 `tests/stream.rs`，先写公开 `strip_reasoning_content` 测试。构造 assistant 带两个 tool call、assistant 无 tool call、user、system、tool 各一条，逐条放入不同的 reasoning 和 prediction。断言保留前者 reasoning，其余清空，五条 prediction 全清空，原切片和内层工具调用与克隆基准逐字段相等。用批 A 共享 `tests/support/provider_messages.rs` 的同一轮样例补充工具结果关联断言。
- [x] 在 `src/stream.rs` 写请求准备单测。用 `ChatRequest { stream: false, ..Default::default() }` 验证线上 JSON 的 `stream` 和 `stream_options.include_usage` 均为 true。显式 `Some(StreamOptions { include_usage: false })` 则仍发送 false。断言输入请求字段原样，且不同调用生成相同的 JSON 字节。含附件仍由 `encode_chat` 返回批 A 的 `EncodeError`。
- [x] 在 `src/wire.rs` 写 chunk 解码单测。至少有两个 choice、一条 role-only delta、两个工具增量（显式 index 1 和缺省 index）、缺省/null/有值 usage。分别断言显式 index 保留、缺省 index 按流式位置 0 计、缺省和 null usage 不覆盖、`{"usage":{}}` 映射为明确的全零 Usage。再断言非对象根、数组冒充 delta 或工具对象、非字符串正文返回解码错误。运行 `cargo test -p arbitrate-deepseek --locked --test stream` 与 `cargo test -p arbitrate-deepseek --locked --lib`，看到缺少入口或映射的失败。
- [x] 在 `lib.rs` 声明私有 `mod stream;` 并重新导出 `StreamEvent` 和 `strip_reasoning_content`。在 `stream.rs` 实现以下约定。

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    ReasoningDelta(String),
    Delta(String),
    ToolCallDelta(ToolCall),
    Done { usage: Usage, finish_reason: String },
}

pub fn strip_reasoning_content(messages: &[Message]) -> Vec<Message> {
    let mut prepared = messages.to_vec();
    for message in &mut prepared {
        message.predicted_next.clear();
        if message.role != "assistant" || message.tool_calls.is_empty() {
            message.reasoning_content.clear();
        }
    }
    prepared
}
```

  在同一模块保留 `fn prepare_stream_request(request: &ChatRequest) -> ChatRequest`，克隆请求、设置流标志并仅补缺省的 `stream_options`。由调用方在续轮前显式运行 `strip_reasoning_content`，与上游 `ChatStream` 的调用关系一致。Task 3 的续轮测试直接验证显式准备后的请求。批 A 的非流式 Chat 继续原有输入语义。

  在 `wire.rs` 提供 `pub(crate) fn decode_stream_chunk(bytes: &[u8]) -> Result<StreamChunk, serde_json::Error>`。`StreamChunk` 含 `choices: Vec<StreamChoice>`、`usage: Option<Usage>`。`StreamChoice` 含 `reasoning_content: String`、`content: String`、`tool_calls: Vec<ToolCall>`、`finish_reason: String`。使用 `WireObject<T>` 包住根、choice、delta、tool、function 和 Usage。复用已有 `InboundCall` 和 `InboundUsage`，提取共同的 `InboundCall → ToolCall` 映射，流式分支将 index 缺省值设为 `Some(0)`，保持批 A 非流式 `None` 语义。空或 null delta 映射为空字段，工具调用的参数片段原样保留。未消费的服务端 choice index 不进入公开事件。

- [x] 重跑上方测试及 `cargo test -p arbitrate-deepseek --locked --test wire`。模块内部临时未被消费的 crate 私有实现可将作用域限定为 `#[cfg(test)]`，Task 3 前移除对应限制。按全局门禁提交 `feat(deepseek): 定义流式聊天事件与 wire 解码`。

### Task 2 · 有界行读取和事件映射

- [x] 在 `stream.rs` 增加脚本片段单测。下表中的字节按切片顺序送入，除非标明传输错误，否则结尾模拟干净 EOF。固定预期从规格手写。

| 输入或边界 | 可观察结果 |
| --- | --- |
| `b"da"`、`br#"ta: {"choices":[{"delta":{"content":"hi"}}]}"#`、`b"\r"`、`b"\n\n"`，另有单片段含多个 data 行 | 产生 `Delta("hi")`。跨片段、跨 CRLF 和同包多行均能解帧。再把一个中文 UTF-8 字符拆到两个传输片段 |
| 空行、`:` 注释、`event:`、前置空格的 `data:`、`data:` 后只有空白、`data: [DONE]` 后的非法 JSON | 跳过空行、注释、非 `data:` 及空 payload，`[DONE]` 终止且忽略后续字节。严格匹配行首 `data:` |
| 干净 EOF 前最后一行无 LF | 处理最后一行一次。若输入以传输错误结束，未分隔的残片归读错误 |
| `b"data: {\"ignored\":\"\xff\",\"choices\":[]}\n\n"` | 即使坏字节位于 DTO 忽略的字段，仍返回 `StreamFailure::Decode`，且该行不产生事件或更新 Usage。单测断言转换后的终态以 `decode_error:` 开头 |
| 一个 choice 同时有 reasoning、正文、两个工具片段，另一个 choice 有正文 | 依 choice 顺序产生 reasoning → 正文 → 两个工具片段 → 下一个 choice 的正文 |
| 两个非空 finish 中间或末尾夹空值；usage 包括缺席、null、两组非空值和明确全零 | finish 保留最后一个非空值。Usage 取最后一个非 null 对象整体，零值对象覆盖旧值，五个 token 字段原样进入终态 |
| 行内容原始字节数恰 1 MiB 与 1 MiB + 1，包含无 LF 的超长输入 | 前者可处理，后者为读错误。LF 位于预算外，CR 计入线长预算随后去除。这是 Rust 的明确边界，验收时记录与上游 Scanner 缓冲的边界差异 |
| ASCII 128/129 字节、在第 128 字节切进中文、恰落在多字节字符末尾 | 128 字节不截，超过时回退到合法 UTF-8 边界并追加 `…`。限额只计算错误消息正文，前缀和省略号另外计算 |

- [x] 运行 `cargo test -p arbitrate-deepseek --locked --lib stream::tests`，确认读取器和终态构造缺失的预期失败。
- [x] 在 `stream.rs` 实现有界行读取器。保存当前部分行 `Vec<u8>` 和当前 chunk 的未消费范围，查找首个 LF 后只拷贝当前行所需前缀，追加前校验 `part.len() <= MAX_LINE_BYTES - line.len()`。无 LF 时保留部分行，等下一 chunk。对完整行先剥离一个末尾 CR，再检查严格的 `data:` 前缀。匹配后先以 `std::str::from_utf8(payload)` 校验完整 payload，失败直接记为 `StreamFailure::Decode`。对有效字符串调用 `.trim()`，跳过空 payload，识别 `[DONE]`，其余以 `.as_bytes()` 交给 `decode_stream_chunk`。超限或未完成的 HTTP 响应归读错误。
- [x] 定义 `ReadOutcome { emitted_any: bool, usage: Usage, finish_reason: String, failure: Option<StreamFailure> }`。`StreamFailure` 区分 `Decode(String)` 和 `Read(String)`。测试用片段驱动与 HTTP 路径使用同一个分行和映射逻辑。每个有效 chunk 先应用 Usage，再按 choice 顺序处理非空 reasoning、非空正文及全部工具增量，随后记录非空 finish。发送成功后才置 `emitted_any`。转换终态时，重开连接错误优先于读错误，其余沿用 finish。分别使用 `decode_error:`、`stream_error:` 加经截断的正文。实现截断时从 128 向前查找 `is_char_boundary`，超过限额才追加 `…`。在此任务中终态构造只返回值，由 Task 3 的流泵负责发送。
- [x] 将尚未接入公开入口的私有读取器、终态和其单测置于同一 `#[cfg(test)]` 子模块或对私有项分别加限制，Task 3 接线时移除实现上的限制。按全局门禁复跑专项单测，提交 `feat(deepseek): 解析有界 SSE 行与流式终态`。

### Task 3 · 公开流式入口、独立重试与取消

- [x] 在 `tests/stream.rs` 用共享回环 HTTP fixture 编写公开入口测试。HTTP 响应使用现有 `Reply::Json`、`Reply::Sse`、`Reply::PausedHeaders`、`Reply::PausedSse`、`Reply::Truncated`。需要正文已部分发送再断开时，`Reply::Truncated` 的 prefix 写入一个完整 `data: …\n\n` 再声明比实际长度更大的 Content-Length。任务专项命令 `cargo test -p arbitrate-deepseek --locked --test stream` 应先因缺少 `chat_stream` 失败。

| 脚本 | 断言 |
| --- | --- |
| 503 → 200 干净空流 → 503 → 200 正常流 | 恰 4 次请求，三次等待均为 500ms。解析服务端记录的首个 body，断言 `stream=true`、缺省的 `stream_options.include_usage=true`；四个 body 逐字相同。仅输出成功流的事件与一个 Done |
| 显式 `include_usage=false`，服务端先刷新 200 响应头，首个 SSE 正文分片等待测试放行 | 放行前 `chat_stream` 已返回接收器，服务端只收到一次请求，实发 JSON 同时包含 `stream=true` 和布尔值 `stream_options.include_usage=false`。放行后依次收到正文增量、唯一 Done，再次接收得到 None |
| 503 → 502；429 → 正常；完整 401 | 分别为 2 次并返回最终 502 的 `Exhausted`、2 次成功、1 次返回 `Api`。最初开流失败由 `chat_stream` 直接返回。`(after 2 attempts)` 对应单次开流层 |
| 401 正文截断；503 正文截断 → 正常；两次 503 正文截断 | 分别为 1 次且返回带 401 状态的 `Api`、2 次且正常完成、2 次且返回 `Exhausted`，其来源为 `Transport`。401 用例断言 `ApiError.message == "status 401: incomplete response body"` 且显示文本没有 attempts 尾注 |
| 空流 → 空流；role/usage-only → 正常；只有非空 finish；坏 JSON → 正常；首个 data 行超限 → 正常 | 请求数分别为 2、2、1、2、2。连续空流只有一个空 finish 的 Done。重开成功时终态使用第二路的 Usage 和 finish |
| 有 reasoning、正文或仅工具增量后，分别遇到非法 JSON 或断流 | 每种已发送事件都独立覆盖，发一条终态且只请求 1 次。核对哨兵类别、终态 Usage、其后 `recv()` 为 None |
| 200 空流 → 503 → 502；200 空流 → 401 | 请求数分别为 3、2。已返回接收器的调用通过 Done 发 `stream_error:`，503/502 用例的尾注按本次重开的 2 次尝试计算 |
| 提前取消、等待响应头时取消、等待正文时取消、开流或泵层退避时取消 | 请求数分别为 0、1、1、1。退避测试等待注入 sleeper 发出进入信号，推进到 499ms 时无新请求；另外的成功用例推进到 500ms 才继续。取消用例在虚拟时钟仍为 0ms 时完成，之后推进也不发包 |
| 消费缓冲已满时取消；不读完直接丢弃接收器 | 触发后 2 秒内对端观察到 EOF 或 connection reset，此期限早于客户端请求和 fixture socket 的超时。各只有 1 次请求。取消用例收到断开信号后排空已入队事件，断言最终为 `None` 且无 `Done` |
| 两次等待初始响应头超时；已发出一个 SSE 增量后等待下一分片超时 | 保持取消值为 false。前者恰 2 次且返回 `Exhausted { attempts: 2, source }`，`source` 为 `Transport` 且底层 `is_timeout()`。后者恰 1 次，先收到增量，再收到一个 `stream_error:` 终态，然后关流 |
| thinking → 工具调用 → 新请求携带 tool result | 至少两次工具续轮。每一轮用 `strip_reasoning_content` 准备历史，再从公开入口发送。断言带工具调用 assistant 的 reasoning、tool_call_id 和原始参数保留，非工具 assistant reasoning 与所有 prediction 缺席，输入历史原样 |

  四次 HTTP 的主验收用例使用以下脚本。真实 499ms/500ms 的边界由独立可推进 sleeper 用例覆盖，本例记录三个请求到的退避时长。

```rust
#[tokio::test]
async fn open_and_pump_retry_budgets_are_independent() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let unavailable = Reply::Json { status: 503, body: "{}".into() };
    let server = MockHttp::start(vec![
        unavailable.clone(),
        Reply::Sse { chunks: vec!["data: [DONE]\n\n".into()], delay_ms: 0 },
        unavailable,
        Reply::Sse {
            chunks: vec![concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},",
                "\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ).into()],
            delay_ms: 0,
        },
    ]);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let waits = observed.clone();
    let client = Client::with_options(
        "fixture-key".into(),
        reqwest::Url::parse(&format!("http://{}/proxy", server.addr)).unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    ).unwrap().with_sleeper(move |duration| {
        waits.lock().unwrap().push(duration);
        std::future::ready(())
    });
    let (_keep_open, cancel) = tokio::sync::watch::channel(false);
    let request = ChatRequest { model: "deepseek-flash".into(), ..Default::default() };
    let mut stream = client.chat_stream(&request, cancel).await.unwrap();
    let events = tokio::time::timeout(Duration::from_secs(5), async {
        let mut events = Vec::new();
        while let Some(event) = stream.recv().await {
            events.push(event);
        }
        events
    }).await.unwrap();
    assert_eq!(events, vec![
        StreamEvent::Delta("ok".into()),
        StreamEvent::Done { usage: Default::default(), finish_reason: "stop".into() },
    ]);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|r| r.path == "/proxy/chat/completions"));
    let sent: serde_json::Value = serde_json::from_slice(&requests[0].raw_body).unwrap();
    assert_eq!(sent["stream"].as_bool(), Some(true));
    assert_eq!(sent["stream_options"]["include_usage"].as_bool(), Some(true));
    assert!(requests.windows(2).all(|pair| pair[0].raw_body == pair[1].raw_body));
    assert_eq!(*observed.lock().unwrap(), vec![Duration::from_millis(500); 3]);
}
```

- [x] 编写独立的 `headers_open_stream_before_first_delta` 集成测试。现有 `Reply::PausedSse` 放行后直接写 HTTP 结束块；为此用例增加 `Reply::SseAfterRelease { release: Arc<(Mutex<bool>, Condvar)>, body: String }`。处理顺序为 `write_sse_headers`（已 flush）、`wait_for_release`、`write_sse_chunk(&mut stream, &body)`、写 HTTP 结束块并 flush。脚本正文如下，每个 data 行后有一个空行。

  ```text
  data: {"choices":[{"delta":{"content":"first"},"finish_reason":"stop"}]}

  data: [DONE]

  ```

  输入 `stream=false` 和 `Some(StreamOptions { include_usage: false })`。保持 watch sender 存活，客户端超时设为 20 秒。闩锁初值为 false，测试在 2 秒内等待 `chat_stream(&request, cancel)` 返回成功，此上界早于 fixture 的 5 秒自动放行。此时断言 `try_recv()` 返回 `TryRecvError::Empty`。在独立作用域读取唯一一条请求的 `raw_body`，按上例解析并分别断言 `as_bool() == Some(true)` 和 `as_bool() == Some(false)`，以便捕获字段缺席。然后设置闩锁为 true 并通知服务端，在 2 秒上界内依次断言 `Delta("first")`、`Done { usage: Usage::default(), finish_reason: "stop".into() }` 和 `None`，最后核对请求总数仍为 1。

- [x] 在共享 mock 增加 `Reply::SseUntilDisconnect { chunks: Vec<String>, body_sent: Option<std::sync::mpsc::Sender<()>>, disconnected: std::sync::mpsc::Sender<()> }`。先写 SSE 响应头和脚本分片，省略终止块并保持连接。从连接读取一个字节，只有 EOF 或 connection reset 才发送断开信号。fixture socket 的读超时为 5 秒，读超时不得发信号。取消与丢弃用例的客户端请求超时设为 20 秒。令测试在请求起点起 2 秒内观察到流已进入对应状态，触发后另设 2 秒的外层 `timeout`，等待 `spawn_blocking` 中有界的 `recv_timeout`。满缓冲用例将 17 个增量放进同一 HTTP 分片，收到 `body_sent` 信号后再用 `Receiver::len() == 16` 确认缓冲已满，等对端断开后再读该接收器。丢弃用例先消费首个可辨识增量，随后丢弃接收器并观察对端断开。
- [x] 独立超时用例使用 1 秒客户端请求超时、5 秒 fixture 超时和 4 秒测试上界。开流超时脚本放两条 `Reply::PausedHeaders`，通过立即完成的 sleeper 去掉退避的真实等待。流中超时脚本通过 `Reply::SseUntilDisconnect` 先发一个正文增量再保持连接，测试消费首个事件后等待读超时。两个用例都保持 watch sender 存活且值为 false，并在结果到达后核对请求数。
- [x] 在 `client.rs` 和 `transport.rs` 使现有 `Client` 和 `Transport` 可克隆以让泵拥有连接配置。将 sleeper 容器从 Box 改为 `Arc<dyn Fn(Duration) -> SleepFuture + Send + Sync>`，其返回值仍为现有装箱 Future。新增 crate 内 `Client::wait_before_reopen(&self, cancel: &mut watch::Receiver<bool>) -> Result<(), Error>`，封装 `transport::wait_retry(cancel, self.sleeper.as_ref())` 与 `Error::Cancelled` 映射。将 `Client::retry` 调用 `retry_call` 的 sleeper 参数也改为 `self.sleeper.as_ref()`，保持批 A 的重试行为。构造器默认值和 `with_sleeper` 用 `Arc::new`，闭包返回值继续使用 `Box::pin`。
- [x] 在 `stream.rs` 实现以下入口和私有开流函数。调用者持有 watch sender，接收器由本方法取得所有权。

```rust
pub async fn chat_stream(
    &self,
    request: &ChatRequest,
    mut cancel: watch::Receiver<bool>,
) -> Result<tokio::sync::mpsc::Receiver<StreamEvent>, Error>;

async fn open_chat_stream(
    &self,
    body: &[u8],
    cancel: &mut watch::Receiver<bool>,
) -> Result<reqwest::Response, Error>;
```

  调用 `prepare_stream_request` 后用 `encode_chat` 编码一次，所有尝试使用该字节副本。开流用 `Client::retry` 包裹整个单次操作，每次通过 `send_json_once(ENDPOINT_CHAT, body.to_vec().into())` 发送。2xx 立即交付 Response。非 2xx 正文完整时用 `ApiError::from_body`。读正文失败时，若已收到 429 或 5xx，则返回去除 URL 的 `Error::Transport`，允许端点层重试。对于其余非 2xx，包括 401 和 3xx，保留 HTTP 状态并用 `ApiError::from_body(status, b"incomplete response body")` 构造 `Error::Api`，端点层只请求一次。将 `retry.rs` 的状态判断提取为 `pub(crate) fn retryable_api_status(status: u16) -> bool`，由流式开流和现有 `retryable` 共同使用。批 A 非流式路径的读错误分类保持原样。归档登记流式开流对永久状态的保留，以及 429/5xx 截断时保留传输错误来源的行为。

- [x] 实现泵。首次开流成功后创建容量 16 的 `mpsc`，启动任务持有 HTTP Response、请求字节和取消接收器。用现有 `until_cancelled` 包住每次 body 读取和等待写入事件，使用另一个 sender 的 `closed()` 与整个泵竞争，使接收器丢弃能立即释放连接。普通结束发一个 `Done`，并释放 sender。取消结束直接关闭发送端，已入队事件仍可被消费。首次开流完成前取消从 `chat_stream` 返回 `Error::Cancelled`。这是 Rust 接口的关闭语义，归档时登记上游取消可能补终态的差异。

  泵层只允许一次重开，判据为首路尚未发送事件、仍未取消且结果为读/解码错误或干净空流。干净空流等于零事件、无 failure、空 finish，usage-only 仍满足。释放第一路 Response 后先等 500ms，再用新一次 `open_chat_stream` 获取独立的端点层预算。成功重开后以新路结果作为终态依据。重开返回永久错误或耗尽时，保留第一路 Usage，把重开错误映射为 `stream_error:`。任何已送出的正文、reasoning 或工具增量均关闭重开资格。

- [x] 复跑 `cargo test -p arbitrate-deepseek --locked --lib --test wire --test chat --test http_fixture --test stream` 和 `cargo test -p arbitrate --locked --test dependency_graph`。运行 `cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings`。并行执行取消用例时使用独立服务和控制通道，实时时钟仅作为失败上界。若改动共享 fixture，复跑 `cargo test -p arbitrate --locked --test mock_http_selftest` 和 `cargo test -p arbitrate-llm --locked --test http_fixture`。提交 `feat(deepseek): 实现可取消的流式聊天与独立重试`。

### Task 4 · 三平台验收并更新计划后发起 PR

- [x] 准备本机依赖审计工具。运行 `cargo deny --version`，预期输出为 `cargo-deny 0.20.2`，与 [CI 工作流](../../../.github/workflows/ci.yml) 一致。若 Cargo 找不到子命令或版本不同，将已安装的 0.20.2 可执行文件所在目录放在当前 shell 的 `PATH` 首位，再次核对版本。新机器可使用该版本的官方预编译包。
- [x] 运行以下门禁。记录基线、实际验收 SHA、工具链、测试通过/失败/忽略数量及依赖图结果。检查 Cargo.lock 与 `45a9b94` 一致。本机在线公告刷新遇到 TLS 错误，使用缓存执行 `cargo deny --workspace --locked --offline check` 通过。Linux 原生 CI 的在线审计通过。

```sh
set -e
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
cargo deny --workspace --locked check
git diff --exit-code 45a9b94 -- Cargo.lock
git diff --check 45a9b94..HEAD
```

- [x] 推送实现提交到 `origin/feat/m1-deepseek-batch-b`。确认同一 SHA 的 GitHub Actions Linux、macOS、Windows 原生 job 全部通过，并在 job 内分别核对 Linux 的 musl 与依赖审计、Windows 的原生 build。
- [x] CI 通过后，给计划标记实际完成项并补上验收 SHA 和链接。将签收快照保存至 `docs/archive/m1-deepseek-batch-b/2026-11-25-m1-plan3-deepseek-batch-b.md`，调整快照内的仓库相对链接。保留指向仓库内 Provider 契约及根目录 `UPSTREAM-REFERENCE.txt` 的导航，并保留 M1 主计划的工作区路径说明。更新 `docs/m1-provider-contract.md`，反向链接快照，并登记 `chat_stream`、事件、续轮调用和取消关闭契约、4 次 HTTP 场景、本计划明确的行为偏差及三平台证据。
- [x] 暂存后用 `git write-tree` 和 `git archive <tree>` 导出到临时目录，校验归档内相对链接及文件存在性。提交 `docs(deepseek): 归档批 B 执行计划与三平台 CI 证据`，推送至功能分支。

归档提交推送后，从该分支发起指向 GitHub `main` 的 PR，并核对目标分支和检查状态。
