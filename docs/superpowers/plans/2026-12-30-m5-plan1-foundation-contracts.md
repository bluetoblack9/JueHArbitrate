# M5 Plan 1 — 前置契约、依赖与底座准备

> 在当前分支基线上交付 M5 并行开发的公共底座：一次性锁定 `arbitrate-surfaces` 所需纯 Rust HTTP/1.1 与内部依赖并声明默认关闭的 `feishu` 特性、补齐 `arbitrate-core::paths` 服务文件路径辅助、固化 `arbitrate-surfaces::rpc` 与 `arbitrate-surfaces::controlplane` 公共类型与端口骨架、重构根 CLI 共享分发顺序与子命令退出码通道，并将 M5 远程控制面存储 Schema（§13）正式写入权威规范，同时核验冻结 `assets/webfrontend.html` 契约清单零偏差。

## 1. 基线与边界

- **前置基线**：当前开发分支 `docs/m5-m6-plans`（含 [M5 阶段拆分](../../plans/m5-surfaces.md) 冻结基线 SHA-256 `6cdea3d55e424382bced89a32a15625050d1789cfd3276aafcecd1502799c7d2`、最新工作流规范 [plan-review.md](../../workflows/plan-review.md) / [code-review.md](../../workflows/code-review.md) V1.4，以及已合入的 `main @ a0e6649` 与 [M4 阶段归档](../../archive/m4/README.md)）。执行前按[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14 核对 [M5 §1–§7](../../plans/m5-surfaces.md)、[DECISIONS.md](../../DECISIONS.md)（`D01`–`D21`）、[CLI 审计](../../cli-source-audit.md)、[Schema 规范](../../m2-state-schema.md)与[依赖图门禁](../../../tests/dependency_graph.rs)。
- **上游参照**：以本机 `UPSTREAM-REFERENCE.local.txt` 覆盖[仓库记录](../../../UPSTREAM-REFERENCE.txt)，只静态查阅本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。缺仓库、缺锁定版本或无法确认对应源码时停止并要求补齐。本计划核对 `internal/rpc/registry.go`、`internal/controlplane/{frontend,executor,bindings,speaker,webfrontend,webfrontend_auth,webfrontend_rpc,webfrontend_subagents,webfrontend_stream,voicefrontend}.go`、`internal/controlplane/feishu/{doc,frontend}.go`、`cmd/seek/main.go`、`internal/{keyscli,servecli}/*.go` 及同包 `*_test.go`。
- **重写与安全红线**：仅用 Rust 与固定工具链（`rust-toolchain.toml`、edition 2024），全链路禁止引入或执行 Go；零新增 C-sys 依赖（Linux musl 静态产物约束，`D05`），严禁开启 `serde_json/preserve_order`（`D03`）；保持 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 字节零改动；保持 `arbitrate-core` / `arbitrate-state` 无网络/无 `tokio` 边界与 `arbitrate-surfaces` ↔ `arbitrate-tui` 双向隔离；仅访问 `~/.arbitrate`（含 `SEEK_HOME` 覆盖）与项目 `.arbitrate`，禁止发现、读取、迁移旧 `~/.seek`/`.seek`。
- **范围边界**：本计划（M5.0，Wave 0）仅交付共享依赖、路径辅助、公共 RPC/Controlplane 类型与端口骨架、根 CLI 共享分发重构与 Schema §13 权威文档。`keys` / `-rpc` / 12 项资产只读方法归 Plan 2；`acp` 归 Plan 3；`-dream` / `-benchmark` 归 Plan 4；`controlplane` 核心引擎与替身归 Plan 5；`WebFrontend` 归 Plan 6；`VoiceFrontend` / `Speaker` / `feishu` 模块实现 / `servecli` 归 Plan 7；五入口联调与阶段收口归 Plan 8。本计划保持 `keys`/`serve`/`acp`/`-rpc`/`-benchmark`/`-dream` 的显式 `"not yet implemented"` 占位及帮助中的 `(planned)` 标注不变。

## 2. 执行任务与接口

下列路径相对仓库根，crate 内路径相对各自目录。每项先从 §3 写出失败的 Rust 测试，确认失败原因后再实现并运行定向验证。

### T1 工作区依赖锁定、`arbitrate-surfaces` 依赖接入与 `feishu` 特性门禁

- [x] 更新根 [Cargo.toml](../../../Cargo.toml) 的 `[workspace.dependencies]` 与 [Cargo.lock](../../../Cargo.lock)（遵循无 C-sys、禁 `h2`、禁 `preserve_order` 约束）：
  - `tokio` 在既有 features 基础上补齐 `"net"` 与 `"io-std"`（供后续 HTTP 监听与 stdio RPC/ACP 使用）；
  - `serde_json` 显式启用 `features = ["raw_value"]`（供 JSON-RPC 2.0 `RawValue` 使用），保持禁用 `preserve_order`；
  - 暴露纯 Rust HTTP/1.1 与恒定时间比较依赖：`hyper = { version = "1", default-features = false, features = ["server", "http1"] }`、`hyper-util = { version = "0.1", default-features = false, features = ["server", "http1", "tokio"] }`、`http = "1"`、`http-body-util = "0.1"`、`subtle = "2"`。核实更新 `Cargo.lock` 仅引入纯 Rust 的 `httpdate`（由 `hyper/server` 触发），绝不启用 `hyper-util/server-auto` 或拉入 `h2` 及任何 C-sys crate。
- [x] 更新 [crates/arbitrate-surfaces/Cargo.toml](../../../crates/arbitrate-surfaces/Cargo.toml)：
  - 接入允许表内已有 workspace 内部依赖：`arbitrate-tools`、`arbitrate-deepseek`、`arbitrate-llm`、`arbitrate-agent`（严格禁止直接或间接依赖 `arbitrate-tui`）；
  - 接入 M5 Wave 1–2 共用外部 workspace 依赖：`serde`、`serde_json`、`tokio`、`hyper`、`hyper-util`、`http`、`http-body-util`、`flate2`、`sha2`、`base64`、`subtle`（使 Wave 1 的 Plan 2/3/5 与 Wave 2 的 Plan 6/7 无需争改清单）；
  - 声明 `[features]`：`default = []`、`feishu = []`（默认关闭的外部渠道特性开关，零外部聊天 SDK 依赖）。
- [x] 扩展 [tests/dependency_graph.rs](../../../tests/dependency_graph.rs)：
  - 新增静态门禁测试校验：① `arbitrate-surfaces` 在 `packages[].features` 中显式声明了 `"feishu"`（防止拼写错误导致空过），默认解析（无 `--all-features`）下 `arbitrate-surfaces` 与根 `arbitrate` 均**未启用** `feishu` 特性，且在默认与 `--all-features` 解析下均不含 `"h2"`、任何外部聊天 SDK、禁止的 C-sys crate 与 `serde_json/preserve_order`；② 显式断言 `arbitrate-surfaces` 与 `arbitrate-tui` 双向不可达（既无直接边也无传递边），同时在 `synthetic_direct_violations` 补齐 `arbitrate-surfaces -> arbitrate-tui` 与 `arbitrate-tui -> arbitrate-surfaces` 反例。

### T2 `arbitrate-core::paths` 服务文件路径辅助

- [x] 扩展 [crates/arbitrate-core/src/paths.rs](../../../crates/arbitrate-core/src/paths.rs) 的 `Paths`（保持既有 `serve_dir(&self)` 不变，纯路径拼接、零 I/O、零建目录、遵循 `SEEK_HOME` 覆盖）：
  - `pub fn serve_bindings(&self) -> PathBuf` → `self.serve_dir().join("bindings.json")`
  - `pub fn serve_web_token(&self) -> PathBuf` → `self.serve_dir().join("web.token")`
  - `pub fn serve_voice_usage(&self) -> PathBuf` → `self.serve_dir().join("voice-usage.jsonl")`
  - `pub fn serve_voice_dir(&self) -> PathBuf` → `self.serve_dir().join("voice")`
- [x] 在 [crates/arbitrate-core/tests/paths.rs](../../../crates/arbitrate-core/tests/paths.rs) 补充单元测试，验证上述 4 个路径均锚定于 `Paths::serve_dir()`、遵守 `SEEK_HOME` 且调用后不创建目录或文件。

### T3 `arbitrate-surfaces::rpc` 公共信封、错误码与 `Registry` 契约骨架

- [x] 新增 `crates/arbitrate-surfaces/src/rpc/{mod.rs,types.rs,registry.rs}` 并在 [crates/arbitrate-surfaces/src/lib.rs](../../../crates/arbitrate-surfaces/src/lib.rs) 导出 `pub mod rpc;`：
  - **错误码常量**（严格对齐 `internal/rpc/registry.go:22-37`）：
    - 标准码：`CODE_PARSE_ERROR = -32700`、`CODE_INVALID_REQUEST = -32600`、`CODE_METHOD_NOT_FOUND = -32601`、`CODE_INVALID_PARAMS = -32602`、`CODE_INTERNAL_ERROR = -32603`；
    - 冻结应用码：`CODE_SESSION_NOT_FOUND = -32001`、`CODE_MEMORY_NOT_FOUND = -32002`、`CODE_PROJECT_NOT_FOUND = -32003`、`CODE_PERMISSION_DENIED = -32004`（预留）、`CODE_RATE_LIMITED = -32005`。
  - **`RpcError`**：`{ pub code: i32, pub message: String, #[serde(skip_serializing_if = "Option::is_none")] pub data: Option<serde_json::Value> }`，实现 `Debug`/`Clone`/`PartialEq`/`Display`（`json-rpc {code}: {message}`）/`std::error::Error`/`Serialize`/`Deserialize`，提供 `RpcError::new(code, impl Into<String>)` 与 `RpcError::with_data(code, impl Into<String>, data)`。
  - **`Request`**：`{ #[serde(default)] pub jsonrpc: String, #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_present_raw")] pub id: Option<Box<RawValue>>, #[serde(default)] pub method: String, #[serde(default, skip_serializing_if = "Option::is_none")] pub params: Option<Box<RawValue>> }`。
    - **缺失字段下的 `id` 恢复与缺省 `id` / 显式 `"id": null` 区分（核心不变量）**：`jsonrpc` 与 `method` 必须标注 `#[serde(default)]`，使缺少 `jsonrpc` 或 `method` 的合法 JSON 对象（如 `{"jsonrpc":"2.0","id":4}` 或 `{"id":3,"method":"a/b"}`）仍能反序列化并保留原 `id`，随后由 `validate(&self) -> Result<(), RpcError>` 校验 `jsonrpc == "2.0"` 与 `!method.is_empty()` 并返回 `CODE_INVALID_REQUEST (-32600)` 以便宿主原样回显 `id`；`id` 使用自定义反序列化器 `deserialize_present_raw`，确保**缺少 `"id"` 键**时为 `None`（`is_notification() == true`），而**显式 `"id": null`** 为 `Some(RawValue("null"))`（`is_notification() == false`，属于正常调用而非通知，对齐 JSON-RPC 2.0 与 `POST /rpc` 204 契约），同时支持 string/number `id` 原始字节回显。
    - 为 `params` 区分缺失（`None`）与存在（`Some(Box<RawValue>)`），不在信封层校验参数结构（留给方法实现返回 `CODE_INVALID_PARAMS`）。
  - **`Response`**：`{ pub jsonrpc: String, pub id: Box<RawValue>, #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_present_raw")] pub result: Option<Box<RawValue>>, #[serde(default, skip_serializing_if = "Option::is_none")] pub error: Option<RpcError> }`：
    - `Response::result(id: Box<RawValue>, value: &impl Serialize) -> Result<Self, RpcError>`（将 `value` 序列化为 `RawValue`，保证 `0`/`""`/`false`/`null` 均保留 `"result": ...` 字段，且 `Response` 经 `deserialize_present_raw` 反序列化 `"result": null` 时仍还原为 `Some(RawValue("null"))` 而非 `None`，序列化失败映射 `CODE_INTERNAL_ERROR`）；
    - `Response::error(id: Box<RawValue>, err: RpcError) -> Self`（无可用/未知 `id` 时调用方传入 `raw_null_id()` 辅助函数产出 `RawValue("null")`）；
    - 序列化保证 `result` 与 `error` 互斥输出，且 `jsonrpc` 恒为 `"2.0"`。
  - **`Registry` 公共接口骨架**（启动期注册、运行期只读并发分发）：
    - `pub type MethodFuture = Pin<Box<dyn Future<Output = Result<serde_json::Value, RpcError>> + Send>>;`
    - `pub type MethodFn = Arc<dyn Fn(Option<Box<RawValue>>) -> MethodFuture + Send + Sync>;`
    - `Registry` 提供 `new()`、`register(&mut self, name: impl Into<String>, handler: MethodFn)`（同名后注册覆盖前者，对齐上游 `last wire wins`）、`contains(&self, name: &str) -> bool`、`len(&self) -> usize`、`is_empty(&self) -> bool`、`dispatch(&self, name: &str, params: Option<Box<RawValue>>) -> MethodFuture`（未知方法返回 `Err(RpcError::new(CODE_METHOD_NOT_FOUND, format!("method not found: {name}")))`）。Plan 2 在此之上补全全套 `Registry` 边界测试、Stdio 3 方法服务及 5 族 12 项只读方法。

### T4 `arbitrate-surfaces::controlplane` 公共端口与领域类型骨架

- [x] 新增 `crates/arbitrate-surfaces/src/controlplane/{mod.rs,frontend.rs}` 并在 [crates/arbitrate-surfaces/src/lib.rs](../../../crates/arbitrate-surfaces/src/lib.rs) 导出 `pub mod controlplane;`：
  - **`ConvID`**：封装非空 `"<frontend>:<native>"` 的值类型（`Clone`/`Debug`/`PartialEq`/`Eq`/`Hash`/`PartialOrd`/`Ord`/`Display`）：
    - `ConvID::new(frontend: &str, native: &str) -> Option<Self>`：要求 `frontend` 非空且不含 `':'`、`native` 非空（允许 `native` 内含 `':'`）；
    - `ConvID::parse(raw: &str) -> Option<Self>`：按首个 `':'` 拆分，任一侧为空返回 `None`；
    - `frontend_name(&self) -> &str`、`native(&self) -> &str`、`as_str(&self) -> &str`；
    - `Serialize` 输出规范字符串，`Deserialize` 复用 `ConvID::parse` 拒绝畸形值（空串、缺冒号、空前缀或空后缀）。
  - **`Inbound` 与 `Reply`**：
    - `Inbound { pub conv: ConvID, pub text: String, pub sender: String, pub event_id: String, pub direct_at: bool }`；
    - `Reply { pub text: String }`。
  - **`RunEvent`**：完整对齐 [src/cli/json_out.rs](../../../src/cli/json_out.rs)、[src/cli/headless.rs](../../../src/cli/headless.rs#L890) 与上游 `internal/controlplane/executor.go:197-223` 的 17 个扁平 JSONL 字段，派生 `Default` 并锁定确切 Rust 类型（与 `arbitrate_core::types::Usage` 及 `m2-state-schema.md` §2.2 一致，避免 Plan 5/6 跨层类型转换漂移）：
    - `#[serde(rename = "type")] pub kind: String`；
    - `#[serde(default, skip_serializing_if = "is_zero_u64")]`：`index: u64`、`bytes: u64`、`tool_calls: u64`、`turns: u64`；
    - `#[serde(default, skip_serializing_if = "is_zero_i64")]`：`prompt_tokens: i64`、`completion_tokens: i64`、`cache_hit_tokens: i64`；
    - `#[serde(default, skip_serializing_if = "is_false")]`：`reasoning: bool`；
    - `#[serde(default, skip_serializing_if = "String::is_empty")]`：`model: String`、`delta: String`、`id: String`、`name: String`、`args: String`、`result: String`、`error: String`、`session_id: String`。
  - **`Frontend` 与 `StreamSender` 端口 trait**（`Send + Sync`，统一复用 `arbitrate_tools::cancel::CancelSignal` 与 `tokio::sync::mpsc::Sender<Inbound>`，使 `HandlerGrace` 停机取消可穿透阻塞的 `send`/`send_stream`）：
    - `pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;`
    - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct FrontendError(pub String);`（实现 `Display`/`std::error::Error`/`From<String>`/`From<&str>`）；
    - `pub trait StreamSender: Send + Sync { fn send_stream<'a>(&'a self, cancel: CancelSignal, conv: &'a ConvID, event: RunEvent) -> BoxFuture<'a, Result<(), FrontendError>>; }`
    - `pub trait Frontend: Send + Sync`:
      - `fn name(&self) -> &str;`
      - `fn run<'a>(&'a self, cancel: CancelSignal, inbound: tokio::sync::mpsc::Sender<Inbound>) -> BoxFuture<'a, Result<(), FrontendError>>;`
      - `fn send<'a>(&'a self, cancel: CancelSignal, conv: &'a ConvID, reply: Reply) -> BoxFuture<'a, Result<(), FrontendError>>;`
      - `fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> { None }`（Rust 侧替代 Go 可选接口断言，Plan 6 `WebFrontend` 覆写返回 `Some(...)`，无运行时 `Any` 反射）。
- [x] 新增 `crates/arbitrate-surfaces/tests/contracts.rs`，覆盖 T3/T4 全部公共类型、序列化不变量、缺失 `jsonrpc`/`method` 时反序列化保留 `id` 并由 `validate()` 返回 `-32600`、`Request` 缺省 `id`（`is_notification() == true`，序列化省略 `"id"`）与显式 `"id": null`（`is_notification() == false`，保留 `"id": null`）的序列化/反序列化往返、假值 `result: null`/`0`/`false`/`""` 序列化与反序列化往返、`Registry` 注册覆盖与 `-32601`、`ConvID` 冒号与坏值边界、真实 `json_out` 形状的 `RunEvent` 解析及带 `CancelSignal` 的 `Frontend`/`StreamSender` 最小桩编译与调用验证。

### T5 根 CLI 共享分发重构与子命令退出码通道（`src/cli/`）

- [x] 扩展 [src/cli/subcommands/mod.rs](../../../src/cli/subcommands/mod.rs) 的返回语义（向后兼容既有 10 个子命令，提前为 Plan 2 `keys` 与 Plan 7 `serve` 预留退出码与输出流通道）：
  - 引入内部退出描述 `pub(crate) enum SubcommandExit { Ok, Fail(String), Exit(i32) }` 及内部转换辅助 `into_code_with(self, on_fail: impl FnOnce(String) -> i32) -> i32`（`Ok` → `0`，`Fail(msg)` 经 `super::fail(msg)` 打 `"arbitrate: {msg}"` 到 stderr 并返回 `1`，`Exit(code)` 直接返回退出码且**绝不重复打印**，满足 `keys` `exit 2` 与 `serve` `0/1/2` 零重打契约）；
  - 既有子命令分支保持原实现不变，通过辅助转换将 `Result<(), String>` 映射为 `SubcommandExit::Ok` / `SubcommandExit::Fail`；未知/未实现分支（含 `keys`/`serve` 占位）统一经 `_ => SubcommandExit::Exit(super::stub(verb))` 返回，确保 `SubcommandExit::Exit` 在生产路径实际被构造（无 `-D warnings` 下 `dead_code` 告警）且退出码与错误输出保持不变。
- [x] 重构 [src/cli/mod.rs](../../../src/cli/mod.rs) 与 [src/cli/pathprompt.rs](../../../src/cli/pathprompt.rs) 的共享分发与交互判定（严格对齐 [CLI 源码审计](../../cli-source-audit.md) 与 `cmd/seek/main.go:1065-2308`）：
  - **修复 `acp` 位置识别**：将 `positional_entry(args)` 改为基于已解析 `Flags` 检查 `flags.positional.first().is_some_and(|arg| arg == "acp")`（与 `unattended::Command::from_flags(&flags)` 一致），使前置顶层 flag（如 `arbitrate -provider=deepseek acp`）正确命中 `acp` 车道，同时保留 `arbitrate acp -version` 遇首位置参数停止解析的既有契约；
  - **对齐分流优先级顺序**：将当前反向的 `flag_route` / `dispatch` 占位顺序修正为上游权威顺序：
    1. 12 个预分发动词（`keys`/`serve` 仍走 `Stub`）→ 顶层帮助预扫 → `Flags::parse` → `shortcut`（`yolo+plan` 冲突 → `version` → `upgrade*` → `install`）→ `--theme` 校验 → `-list`；
    2. 其后进入主分流顺序：**`-dream`**（早于会话/Agent，当前走 `Stub("-dream")`）→ **`autopilot`**（`unattended::Command::Autopilot`）→ **`-benchmark`**（当前走 `Stub("-benchmark")`）→ **`-rpc`**（当前走 `Stub("-rpc")`）→ **`acp`**（当前走 `Stub("acp")`）→ **`goal`**（`unattended::Command::Goal`）→ print / `-json` / TUI。
  - **同步非交互判定**：在 `uses_headless` / `pathprompt::will_use_tui` / `is_interactive_invocation` 中统一排除 `acp`（含带前置 flag 形态）、`-rpc`、`-dream`、`-benchmark`，确保上述入口永不触发首次向导、Windows PATH 提示或 TUI。
  - 保持 [src/cli/help.rs](../../../src/cli/help.rs) 对 `keys`/`serve`/`acp` 的 `(planned)` 标注不变（分别由 Plan 2/7/3 在交付时移除）。
- [x] 更新 [tests/cli_scaffold.rs](../../../tests/cli_scaffold.rs)：保留全部既有短路/帮助/列表/占位断言，新增组合优先级与非交互回归用例：
  - `-dream -rpc` → `-dream` 胜出；`-dream autopilot` → `-dream` 胜出；`-benchmark=sample autopilot` → `autopilot` 胜出（在清理后的隔离环境变量下不命中 `-benchmark` 占位，直接进入 `autopilot` 入口验证）；`-benchmark=sample -rpc` → `-benchmark` 胜出；`-benchmark=sample goal` → `-benchmark` 胜出；`-rpc acp` → `-rpc` 胜出；`-rpc goal` → `-rpc` 胜出；`-provider=deepseek acp` → `acp` 胜出；
  - 单元测试覆盖 `is_interactive_invocation` 与 `pathprompt::will_use_tui` 对 `["-provider=deepseek", "acp"]`、`["-rpc"]`、`["-dream"]`、`["-benchmark=sample"]` 均返回 `false`，以及 `SubcommandExit::{Ok, Fail, Exit(2)}` 退出码与 stderr 零重复打印行为。
- [x] 核实 M4 移交至 M5 的三处既有接口可用且签名稳定（静态核对）：`arbitrate_agent::autopilot::guard::command_guard()`、`src/cli/headless.rs` 的 `!flags.no_cron_tick` 门控、`arbitrate_tools::routines::{notify::SpeakerDispatcher, tick::TickOptions::speaker}`。

### T6 M5 远程控制面存储 Schema（§13）定稿与冻结前端契约核对

- [x] 同步更新 [docs/m2-state-schema.md](../../m2-state-schema.md)：
  - 在 §1.5 索引清单中分别归类登记：将 `bindings.json` 归入 §1.5 第 1 类强一致文件，将按行独立 JSONL `voice-usage.jsonl` 归入 §1.5 第 2 类遥测统计特例（同 `.stats.jsonl`，坏行跳过计数并告警），并在 §1.5 显式例外列中与 `.arbitrate/project-id` 并列登记纯文本密钥例外 `web.token`；
  - 新增 `## §13 远程控制面存储（M5）`，固化以下 Rust 自有格式与不变量（零 `~/.seek/serve/` 发现/读取/迁移）：
    - **根目录**：`Paths::serve_dir()`（`~/.arbitrate/serve/`，受 `SEEK_HOME` 覆盖，懒创建 `0700`）。
    - **`bindings.json`**（`Paths::serve_bindings()`）：单个 JSON 对象 `{ "schema_version": 1, "bindings": [ { "conv_id": "<frontend>:<native>", "project_abs_path": "...", "session_id"?: "...", "yolo"?: bool, "updated_at": i64 } ] }`（`updated_at` 为 UTC Unix 秒 `i64`；`session_id` 默认 `""` 序列化省略空串，`yolo` 默认 `false` 序列化省略 `false`）；进程内互斥锁 + 原子写 `0600`；缺失视为空表（零建目录/零写盘）；`schema_version` 缺失/非 `1`、损坏 JSON、空 `project_abs_path`、非法或重复 `conv_id` 一律 hard error（`D09`，禁止静默覆写丢绑定）。
    - **`voice-usage.jsonl`**（`Paths::serve_voice_usage()`）：每行独立 JSON 对象 `{ "schema_version": 1, "ts": i64, "conv": "<frontend>:<native>", "billable_chars": u64, "cost_usd": f64, "outcome": "played" | "wav_fallback" }`（`0600` 追加写，写失败 best-effort 告警 stderr 且不阻断已发送文本回复；读取侧按 §1.5 遥测特例跳过坏行并计数告警）。
    - **`web.token`**（`Paths::serve_web_token()`）：纯文本密钥显式例外（不加 `schema_version`，同 `.arbitrate/project-id`），`0600` 原子创建；仅当文件缺失（`NotFound`）时生成 24 字节 OS CSPRNG → 48 位小写 hex 并原子落盘；文件已存在但不可读、或 trim 后长度 `< 16` 字符时明确报错，绝不静默覆盖重生成。
    - **`voice/*.wav`**（`Paths::serve_voice_dir()`）：临时合成音频文件（`0700`/`0600`），播放成功后删除，无播放器或播放失败时保留在磁盘并记录路径作为降级交付。
- [x] 核对冻结资产完整性：运行 `tests/assets.rs` 确认 `assets/webfrontend.html`（1,267 行）、`assets/LICENSE`、`assets/NOTICE` SHA-256 零变动，且 [M5 §3.1](../../plans/m5-surfaces.md#31-冻结-assetswebfrontendhtml-客户端契约清单静态提取自当前仓内冻结原件) 已完整覆盖页面全部端点、请求头、SSE 事件与 RPC 字段。
- [x] 本计划 PR 同步回写 [docs/MIGRATION.md](../../MIGRATION.md) §1（M5 汇总行由 `占位概要` 更新为 `进行中（Plan 1 ...）`，刷新 `当前开工入口` 指向已冻结的 M5 阶段拆分与 Plan 1）与新增 §3.4（M5 子计划进度表），保留 M3/M4 延后手测条目不变（三平台 CI 通过后按常规归档流程回写 Plan 1 的 `CI 已通过` 状态与归档 README）。

## 3. 行为覆盖记录

上游测试名为静态追溯锚点。下表 Rust 列为实施时必须覆盖的场景；完成后将最后一列替换为实际用例路径、结果或有依据的偏差与负责阶段。全部测试使用 Rust 合成数据与临时目录，零 Go 依赖。

| 本地 Seek 源码或同包测试 | 任务与 Rust 验收场景 | 实施证据 |
| --- | --- | --- |
| `internal/controlplane/buildtags_test.go`（默认构建隔离 `feishu`）、总纲约束 5/8 | T1，`tests/dependency_graph.rs` 覆盖 `arbitrate-surfaces` 显式声明 `"feishu"`、默认解析下 `arbitrate-surfaces` 与 `arbitrate` 未启用 `feishu`、默认与 `--all-features` 零 `"h2"` / 零 C-sys 与禁 `serde_json/preserve_order`、`arbitrate-surfaces` ↔ `arbitrate-tui` 双向隔离及合成反例 | macOS arm64 / Rust 1.90.0 通过：`tests/dependency_graph.rs` 10/10（含 `real_workspace_surfaces_isolation_feishu_default_off_and_no_h2` 与 `synthetic_direct_violations` 双向反例）；`Cargo.lock` 仅新增纯 Rust `httpdate v1.0.4` |
| `internal/paths`（`ServeDir` 及 `serve/{bindings.json,web.token,voice-usage.jsonl,voice}` 落位） | T2，`crates/arbitrate-core/tests/paths.rs` 覆盖 `serve_bindings`/`serve_web_token`/`serve_voice_usage`/`serve_voice_dir` 锚定 `serve_dir()`、遵守 `SEEK_HOME`、零目录创建与无 `~/.seek` 回退 | macOS arm64 / Rust 1.90.0 通过：`crates/arbitrate-core/tests/paths.rs` 14/14（含 `serve_paths_anchor_under_serve_dir_and_stay_lazy`） |
| `internal/rpc/registry.go`、`registry_test.go`、`webfrontend_rpc_test.go`（标准码 `-32700..-32603`、应用码 `-32001..-32005`、缺失 `jsonrpc`/`method` 恢复 `id` 报 `-32600`、`id` 原始回显、缺省 `id` 通知 vs 显式 `id:null`、`result:null` 往返保留、注册覆盖与 `-32601`） | T3，`crates/arbitrate-surfaces/tests/contracts.rs` 覆盖全部 10 个错误码常量、缺失 `jsonrpc`/`method` 反序列化保留 `id` 并由 `Request::validate` 返回 `-32600`、`Request` 缺省 `id`（省略 `"id"` 且 `is_notification() == true`）与显式 `"id":null`（保留 `"id":null` 且 `is_notification() == false`）的序列化/反序列化往返、string/number `id` 原样回显、`Response::result` 序列化与反序列化保留 `null`/`0`/`false`/`""`、`Registry` 未知方法 `-32601` 与后注册覆盖 | macOS arm64 / Rust 1.90.0 通过：`crates/arbitrate-surfaces/tests/contracts.rs` 7/7（`rpc_error_codes_match_frozen_contract`、`rpc_request_recovers_id_on_missing_fields_and_distinguishes_absent_vs_null_id`、`rpc_response_preserves_falsy_and_null_results_across_roundtrip`、`rpc_registry_dispatches_overwrites_and_reports_method_not_found`），默认与 `--all-features` 全绿 |
| `internal/controlplane/frontend.go`、`frontend_test.go`（`ConvID` 首冒号拆分、原生 ID 含冒号、坏值拒绝）、`executor.go`（`RunEvent` 17 字段）、`webfrontend_stream.go`（可选 `StreamSender` 与取消透传） | T4，`crates/arbitrate-surfaces/tests/contracts.rs` 覆盖 `ConvID::new`/`parse` 合法与非法形态（含 `frontend` 含冒号拒收、`native` 含冒号保留、反序列化拒坏值）、`RunEvent` 锁定字段类型对真实 `json_out` 稀疏 JSONL 行的解析、以及带 `CancelSignal` 的 `Frontend`/`StreamSender` 默认 `None` 与自定义 `Some(...)` 异步调用 | macOS arm64 / Rust 1.90.0 通过：`crates/arbitrate-surfaces/tests/contracts.rs` 7/7（`conv_id_validates_split_and_serialization`、`run_event_deserializes_sparse_cli_json_lines`、`frontend_and_optional_stream_sender_honor_cancellation`），默认与 `--all-features` 全绿 |
| `cmd/seek/main.go:924-946,1065-1248,1952-2308`、`cli-source-audit.md`（J3/J10/J13/J15 分发优先级、前置 flag + `acp`、子命令退出码与零重打） | T5，`tests/cli_scaffold.rs` 与 `src/cli/` 单元测试覆盖 `-dream > autopilot > -benchmark > -rpc > acp > goal` 完整组合优先级（含 `-benchmark=sample autopilot` 与 `-rpc goal`）、前置 flag + `acp` 识别、`is_interactive_invocation` 与 `pathprompt::will_use_tui` 对 `acp`/`-rpc`/`-dream`/`-benchmark` 均返回 `false`、`SubcommandExit::{Ok, Fail, Exit(2)}` 退出码与零重复打印，以及全部既有占位与短路断言零回归 | macOS arm64 / Rust 1.90.0 通过：`tests/cli_scaffold.rs` 11/11、`arbitrate --lib` `subcommand_exit_preserves_direct_codes_without_reprinting` 1/1（lib 92 passed / 2 ignored）、`tests/cli_pathprompt.rs` 8/8、`tests/cli_contract.rs` 9/9 |
| `assets/webfrontend.html`（冻结原件）、`internal/controlplane/{bindings,speaker,webfrontend}.go` 持久化边界、`m2-state-schema.md` §1.5/§13 | T6，`tests/assets.rs` 验证冻结 HTML/LICENSE/NOTICE 字节零变化；静态核查 `docs/m2-state-schema.md` §1.5 与 §13 覆盖 `bindings.json`（含空路径/重复 `conv_id` 硬报错）、`voice-usage.jsonl`（遥测特例与 `"played"\|"wav_fallback"`）、`web.token`（`NotFound` 生成与 `<16` 字符硬报错）及 `voice/*.wav` 规则无歧义 | macOS arm64 / Rust 1.90.0 通过：`tests/assets.rs` 5/5；`docs/m2-state-schema.md` §1.5/§13 与 `docs/MIGRATION.md` §1/§3.4 已同步，`git diff --check` 退出 0；全工作区 `cargo test --workspace --locked -- -q` 208 目标 **2,116 passed; 0 failed; 9 ignored** |

## 4. T7 本地验收范围与交付

- **计划位置与本地测试范围**（按 [plan-review.md §4](../../workflows/plan-review.md#执行计划的本地验收范围) 明确声明）：
  - 本计划为 **M5 中间计划**（阶段收口归 Plan 8）。
  - **升级理由**：本计划修改工作区依赖清单（`Cargo.toml`、`Cargo.lock`）、基础路径 crate（`arbitrate-core::paths`）、依赖图门禁（`tests/dependency_graph.rs`）以及根 CLI 公共分发入口（`src/cli/{mod,subcommands/mod,pathprompt}.rs`），影响范围覆盖全工作区构建解析与所有 CLI 入口，符合 `plan-review.md` §4 的全工作区升级条件，因此本地最终门禁**显式升级为全工作区测试**。
- [x] 开发期先跑受影响定向测试，最终实现基线在仓库根目录执行以下检查（避免重复安排已由 `--workspace` 覆盖的单目标命令，仅单独保留非默认特性与静态门禁）：

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test -p arbitrate-surfaces --locked --all-features -- -q
cargo test --workspace --locked -- -q
```

  - 说明：`cargo test --workspace --locked -- -q` 已覆盖默认特性下的 `tests/dependency_graph.rs`（其内部同时执行默认与 `--all-features` 的 `cargo metadata` 检查）、`tests/assets.rs`、`tests/cli_scaffold.rs`、`tests/cli_contract.rs`、`tests/cli_pathprompt.rs`、`arbitrate-core/tests/paths.rs`、`arbitrate-surfaces/tests/contracts.rs` 及全工作区其余回归；`cargo test -p arbitrate-surfaces --locked --all-features -- -q` 单独验证开启 `feishu` 特性后的编译与契约测试；开发修复期可单独定向运行受影响目标加速迭代，最终基线须完整通过上面 4 条命令及 `git diff --check`。
- [ ] 按 [code-review.md](../../workflows/code-review.md) 完成正式评审与独立全量复评，推送实现分支验证实现 SHA 的 Linux（含 `cargo deny` 依赖审计与 musl 静态构建/冒烟）、macOS、Windows 三平台原生 CI 全绿，回写 `docs/MIGRATION.md` 与 `docs/archive/m5-plan1-foundation-contracts/README.md`，发 PR 经检查通过后按授权以 merge commit 合并至 `main` 并清理本地分支。

## Review Status

- **状态**：已通过（已冻结，仅限 M5 Plan 1 执行计划）
- **计划基线**：正文第 1–143 行（含第 143 行末 LF，排除本节及前置空行），最终冻结基线 SHA-256 为 `64c7447cf95972f5e18cfc2b313332ca9c4abb79d751dcee00df9227c8f21df5`（后续复核正文时排除本节、前置空行及实施进度/证据更新，将勾选框还原为未勾选、§3 实施证据列还原为“待实施”）。正式评审通过起点基线（正文第 1–142 行）SHA-256 为 `1e110efb4cfa30f63341f224e7b69b3e33163221bfcc560b722f5e374d77c935`。
- **本次阶段**：独立全量复评
- **轮次**：正式完整评审 2/3、独立全量复评 2/3（复评起点 `1e110efb...`，第 1 轮由未参与首评的独立只读评审者检出并修正 1 项 P1 `IR-P1-1` 及 2 项 P2 `IR-P2-1`/`IR-P2-2`，第 2 轮复核确认全部闭环且 0 新增 P0/P1）。
- **本地验收范围（仅执行计划）**：M5 中间计划，但因涉及工作区依赖清单（`Cargo.toml`/`Cargo.lock`）、`arbitrate-core::paths`、`tests/dependency_graph.rs` 与根 CLI 公共分发入口，按 `plan-review.md` §4 升级为本地全工作区测试 + `arbitrate-surfaces --all-features` 测试，位置见 §4 T7。
- **评审基线**：[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14、[M5 阶段拆分](../../plans/m5-surfaces.md)（冻结基线 `6cdea3d5...`）、[DECISIONS.md](../../DECISIONS.md)（`D01`–`D21`）、[CLI 审计](../../cli-source-audit.md)、[Schema 规范](../../m2-state-schema.md)、[dependency_graph.rs](../../../tests/dependency_graph.rs)；当前分支 `docs/m5-m6-plans @ 5eb8552`；本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`。
- **功能覆盖**：见 §3 全部 6 组行为覆盖映射与 §4 T7 验收命令，完整覆盖 M5.0 Plan 1 全部范围（含 M4 三处移交接口核实与冻结前端契约复核）；Plan 2–8、M6 与 M6 后协议演进边界见 §1。
- **完整评审覆盖及复核**：已完成（正式评审 2 轮与未参与首评的独立全量复评 2 轮均完成，全部 19 处相对路径及 2 处锚点静态核对无误）。
- **已解决 P0/P1**：
  - 正式评审已解决：
    - `P0-1`（T3、T4、§3）：为 `rpc::Request` 的 `jsonrpc`/`method`/`params` 补 `#[serde(default)]` 并对 `Request.id` 与 `Response.result` 统一使用 `deserialize_present_raw`，修复缺失 `jsonrpc`/`method` 时无法恢复原 `id` 报 `-32600` 及 `"result": null` 反序列化丢失问题。
    - `P1-1`（T6、§3）：将 `voice-usage.jsonl` 的 `outcome` 枚举对齐上游 `internal/controlplane/speaker.go:138-139`（`"played" | "wav_fallback"`）。
    - `P1-2`（T4、§3）：锁定 `RunEvent` 全部 17 个字段的 Rust 类型（tokens 用 `i64` 对齐 `Usage`，计数用 `u64`），为 `Frontend::send` 与 `StreamSender::send_stream` 补齐 `CancelSignal`，清理 `FrontendError` 草案表述冲突。
    - `P1-3`（T7）：将根包无特性的冗余 `--all-features --test dependency_graph` 替换为 `cargo test -p arbitrate-surfaces --locked --all-features -- -q`，真实编译验证 `feishu` 特性。
    - `P1-4`（T5、§3）：`subcommands` 未实现分支统一走 `_ => SubcommandExit::Exit(super::stub(verb))` 避免 `-D warnings` 下 `dead_code`，并补齐 `-benchmark=sample autopilot`、`-rpc goal` 优先级及 `pathprompt::will_use_tui` 回归。
    - `P1-5`（T6、§3）：明确 `m2-state-schema.md` §1.5 对 `bindings.json`（强一致）、`voice-usage.jsonl`（遥测坏行跳过）与 `web.token`（纯文本例外）的分类，并补全 `bindings.json` 默认值/空路径/重复 `conv_id` 及 `web.token` `NotFound` 生成规则。
  - 独立全量复评新增解决：
    - `IR-P1-1`（T3、T4、§3）：为 `rpc::Request` 的 `id` 与 `params` 补 `skip_serializing_if = "Option::is_none"`，避免通知 `Request { id: None, .. }` 序列化输出 `"id": null` 导致反序列化往返后 `is_notification()` 误翻转为 `false`，并在 `contracts.rs` 与 §3 补齐通知 vs 显式 `"id": null` 序列化/反序列化往返用例。
- **未解决 P0/P1**：无。
- **延后 P2**：无（`P2-1`/`P2-2`/`IR-P2-1`/`IR-P2-2` 均已同期闭环）。
- **结论**：**已通过（已冻结）**。具备按授权基于当前分支切换至 Plan 1 实施分支并开工实施 M5 Plan 1 的全部前置条件。
