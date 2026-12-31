# M5 Plan 5 — `controlplane` 核心引擎（`frontend`/`fake`/`bindings`/`executor`/`router`/`serve`）

> 在已合入的 M5 Plan 1 / Plan 2 / Plan 3 基线（`main @ 58cc119`）之上，交付远程控制面 `arbitrate-surfaces::controlplane` 的完整核心引擎：基于 Plan 1 已冻结的 `frontend` 端口契约实现 `FakeFrontend`（测试与 `--frontend=fake` 共用）、遵循 `docs/m2-state-schema.md §13` 的 `BindingStore`（`schema_version = 1` + `i64` UTC + `D09` 损坏硬报错）、复用 `arbitrate-tools::bgjob::{ProcessTree, PipeReader}` 实现跨平台进程树清理与单任务内联并发流式 JSONL 折叠及单次自愈的 `Executor`、含 EventID 有界 LRU 去重 / 5 条控制指令 / `StreamSender` 实时转发 / Plan 7 可选 `ReplySpeaker` 播报端口的 `Router`，以及多前端扇入 / 三阶段优雅排空 / `ExitCode` 0/1/2 单一权威映射的 `Serve` 生命周期监督器。本计划仅交付库层核心引擎与自动化测试，不接入根 CLI（`serve` CLI 装配归 Plan 7，Web 前端归 Plan 6），与 Wave 1 并行泳道（Plan 4）保持零文件交集。

## 1. 基线、边界与并行开发约束

- **前置基线**：`main @ 58cc119`（含已合入的 [M5 阶段拆分](../../plans/m5-surfaces.md) 冻结基线、`plan-review.md` / `code-review.md` V1.4、[M5 Plan 1 前置契约、依赖与底座准备](./2026-12-30-m5-plan1-foundation-contracts.md) PR #36、[M5 Plan 3 ACP](./2026-12-30-m5-plan3-acp.md) PR #37 及 [M5 Plan 2 `keys` 与 `-rpc`](./2026-12-30-m5-plan2-keys-rpc.md) PR #38）。当前工作树分支 `feat/m5-plan5-controlplane-core` 基于 `main @ 58cc119` 创建。执行前按[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14 核对 [M5 §1–§7](../../plans/m5-surfaces.md)、[DECISIONS.md](../../DECISIONS.md)（`D01`–`D21`）、[M2 Schema 规范 §13](../../m2-state-schema.md#13-远程控制面存储m5)与[依赖图门禁](../../../tests/dependency_graph.rs)。
- **上游参照**：以本机 `UPSTREAM-REFERENCE.local.txt` 优先、[仓库记录](../../../UPSTREAM-REFERENCE.txt)兜底定位本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（仅静态只读查阅）。本计划核对：`internal/controlplane/frontend.go` + `frontend_test.go`（4 项）、`internal/controlplane/fake/fake.go`、`internal/controlplane/bindings.go` + `bindings_test.go`（14 项）、`internal/controlplane/executor.go` + `executor_{unix,windows}.go` + `executor_test.go`（23 项）、`internal/controlplane/router.go` + `router_test.go`（25 项）、`internal/controlplane/serve.go` + `serve_test.go`（9 项），共 **75 项**上游单测，并交叉核对 `internal/controlplane/speaker.go`（`Speak` 签名）、`webfrontend*.go` 与 `internal/servecli/servecli.go` 的下游调用面。
- **重写与安全红线**：
  - 仅用 Rust 与固定工具链（`rust-toolchain.toml`、edition 2024），全链路禁止引入或执行 Go；
  - **零新增/修改依赖**：**不修改**根 `Cargo.toml` 与 `Cargo.lock`，`crates/arbitrate-surfaces/Cargo.toml` 不增删任何 `[dependencies]` / `[dev-dependencies]`（仅追加 2 段 `[[test]] harness = false` 声明用于与上游 `TestMain` 一致的跨平台纯 Rust 自重入子进程替身，复用仓库既有 `tests/cron_process.rs` 与 `crates/arbitrate-tools/tests/sandbox_trampoline.rs` 惯例）；`crates/arbitrate-surfaces/tests/` 零引入 `tempfile`，使用纯 `std` RAII 临时目录辅助；
  - **`arbitrate-surfaces`（含测试代码）零 `unsafe`**：跨平台进程树清理全部复用 `arbitrate-tools::bgjob::{ProcessTree, PipeReader, SpawnSpec}`，绝不在 `arbitrate-surfaces` 重复编写平台 FFI；测试中环境变量隔离采用子进程 `Command::env(...)` 自重入或依赖注入，绝不调用 edition 2024 `unsafe fn std::env::set_var`；
  - 保持 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 原始字节零改动；保持 `arbitrate-core` / `arbitrate-state` 无网络/无 `tokio` 边界与 `arbitrate-surfaces` ↔ `arbitrate-tui` 双向隔离；
  - 仅访问 `~/.arbitrate/serve/bindings.json`（含 `SEEK_HOME` 显式覆盖），禁止发现、读取或迁移旧 `~/.seek`/`.seek`；子进程默认二进制名为 `"arbitrate"`（绝非 `"seek"`），诊断与错误文案统一使用 `arbitrate`（保留协议字段名及 `SEEK_*` 环境变量名）。
- **已知规格核对与偏差声明**（上游源码优先于摘要文档）：
  - **全局并发默认值 `DEFAULT_EXEC_MAX_PARALLEL = 4`**：经核对上游 `internal/controlplane/executor.go:34` 与 `internal/servecli/servecli.go:245-254`（及 [crates/arbitrate-core/src/config.rs](../../../crates/arbitrate-core/src/config.rs#L111)），执行器默认全局并发上限单一权威值为 **`4`**（纠正 `docs/plans/m5-surfaces.md:193` 摘要笔误所写的 `2`），`max_parallel == 0` 时回退 `4`，且通过 `Executor::max_parallel()` 暴露给 Plan 7 启动日志。
  - **`bindings.json` Schema §13 与损坏硬报错（`D01`/`D05`/`D09`）**：上游 Go `bindings.go` 使用裸 JSON 数组 + RFC3339 `updated_at` 并在文件损坏/空文件/单项畸形/重复 `conv_id` 时静默重置或跳过；按 Rust 权威契约 [docs/m2-state-schema.md §13](../../m2-state-schema.md#13-远程控制面存储m5) 与 `D09`，本计划严格采用 `{ "schema_version": 1, "bindings": [...] }` + `i64` UTC 秒，缺失文件返回空表且不创建目录/文件，而缺失或非 `1` 的 `schema_version`、空文件、裸数组、损坏 JSON、空 `project_abs_path`、非法或重复 `conv_id` **一律返回显式 `BindingStoreError::Corrupt` 且绝不覆写磁盘原文件**（§3 逐条登记该 4 项上游用例的 Rust 硬报错映射）。
- **Wave 1 并行开发划界（Plan 5 与 Plan 4 零冲突约定）**：
  - **Plan 5 独占新增文件**（与其他并行分支零交集）：
    - `crates/arbitrate-surfaces/src/controlplane/{fake.rs,bindings.rs,executor.rs,router.rs,serve.rs}`
    - `crates/arbitrate-surfaces/tests/{controlplane_fake.rs,controlplane_bindings.rs,controlplane_executor.rs,controlplane_router.rs,controlplane_serve.rs}`
    - `crates/arbitrate-surfaces/tests/cp_stub/mod.rs`（`controlplane_executor` 与 `controlplane_router` 共享的跨平台纯 Rust 自重入子进程替身及 `run_harness` 辅助）
  - **Plan 5 受控增量修改文件**（仅限控制面与既有进程树可见性，不触碰根 CLI、ACP、RPC、Dream 或其他泳道）：
    - [crates/arbitrate-tools/src/bgjob/proc_unix.rs](../../../crates/arbitrate-tools/src/bgjob/proc_unix.rs)、[proc_windows.rs](../../../crates/arbitrate-tools/src/bgjob/proc_windows.rs)、[proc_other.rs](../../../crates/arbitrate-tools/src/bgjob/proc_other.rs)：仅将已存在的 `PipeReader::consume`（`pub(crate)` → `pub`）与 `ProcessTree::spawn_with_overrides`（`pub(super)` → `pub`）两处方法可见性提升为 `pub`（3 文件各 2 词改动，零逻辑修改，零行为回归）；
    - [crates/arbitrate-surfaces/src/controlplane/mod.rs](../../../crates/arbitrate-surfaces/src/controlplane/mod.rs)：导出新增 5 个子模块及稳定公共类型重导出（保留 Plan 1 既有全部 `pub use frontend::{...}` 零破坏）；
    - [crates/arbitrate-surfaces/Cargo.toml](../../../crates/arbitrate-surfaces/Cargo.toml)：仅在文件末尾追加 2 段 `[[test]]` 声明（`controlplane_executor`、`controlplane_router`，均 `harness = false`），零依赖改动。
  - **禁止触碰范围**：绝不修改根 `Cargo.toml`、`Cargo.lock`、`crates/arbitrate-surfaces/src/controlplane/frontend.rs` 已冻结公共签名、`crates/arbitrate-surfaces/src/{rpc,acp,sessionexport}/`、`src/cli/`、`crates/arbitrate-agent/`、`crates/arbitrate-core/`、`crates/arbitrate-state/`、`assets/*`、`tests/fixtures/*`。
- **范围与延后边界**：
  - 本计划交付 `controlplane` 核心引擎全套库实现与自动化测试（供 Plan 6 `WebFrontend` 与 Plan 7 `VoiceFrontend` / `Speaker` / `servecli` 直接消费）；
  - `WebFrontend`（HTTP/SSE/鉴权/CSP/gzip/RPC 托管/subagents 推送）归 [M5 Plan 6](../../plans/m5-surfaces.md#d2-webfrontend-全量实现plan-6--wave-2-并行泳道-5)；`VoiceFrontend`、`Speaker`（实现 Plan 5 定义的 `ReplySpeaker` 端口）、`servecli` 与 `arbitrate serve` 根 CLI 接线归 [M5 Plan 7](../../plans/m5-surfaces.md#m55-批-e语音前端-voicefrontend--speaker-tts--feishu-特性门控--servecli-装配plan-7--wave-2-并行泳道-6)。

## 2. 执行任务与接口

下列路径相对仓库根，crate 内路径相对各自目录。每项先从 §3 写出失败的 Rust 测试，确认失败原因后再实现并运行定向验证。

### T1 `bgjob` 可见性出口、`controlplane::fake` 与 `frontend` 契约复核

- [x] 提升 `arbitrate-tools::bgjob` 两个既有方法的跨 crate 可见性（不改变任何签名或内部行为）：
  - [crates/arbitrate-tools/src/bgjob/proc_unix.rs](../../../crates/arbitrate-tools/src/bgjob/proc_unix.rs)、[proc_windows.rs](../../../crates/arbitrate-tools/src/bgjob/proc_windows.rs)、[proc_other.rs](../../../crates/arbitrate-tools/src/bgjob/proc_other.rs)：
    - `PipeReader::consume`: `pub(crate) async fn consume` → `pub async fn consume`
    - `ProcessTree::spawn_with_overrides`: `pub(super) fn spawn_with_overrides` → `pub fn spawn_with_overrides`
  - 复核 [crates/arbitrate-surfaces/src/controlplane/frontend.rs](../../../crates/arbitrate-surfaces/src/controlplane/frontend.rs) 与 [crates/arbitrate-surfaces/tests/contracts.rs](../../../crates/arbitrate-surfaces/tests/contracts.rs) 已完整覆盖 `ConvID`、`Inbound`、`Reply`、`RunEvent`、`Frontend`、`StreamSender` 契约（不破坏任何既有导出）。
- [x] 新增 `crates/arbitrate-surfaces/src/controlplane/fake.rs`（对齐 `internal/controlplane/fake/fake.go:1-47` 与 `internal/servecli/servecli.go:56`）：
  - `pub struct FakeFrontend`：
    - 构造：`FakeFrontend::new(name: impl Into<String>) -> Self`（空名称时默认 `"fake"`）与 `impl Default for FakeFrontend`（等价 `Self::new("fake")`）；支持可选终端输出构造器 `with_writer(...)`（**默认静默关闭**，确保 Plan 7 `--frontend=fake` 保持与上游 `fake/fake.go:41-47` 一致的静默占位行为）；
    - **零启动竞态注入通道**：在 `FakeFrontend::new` 构造时即创建内部 `mpsc::unbounded_channel::<Inbound>()`，永久持有发送端 `push_tx: mpsc::UnboundedSender<Inbound>`，接收端 `push_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>` 供 `run()` 消费；调用方在 `serve()` 启动前或启动后任意时刻调用 `push(msg)` 均确定性排队，无竞态丢失；
    - 同步短锁 `std::sync::Mutex<Vec<(ConvID, Reply)>>` 记录 `sent`（绝不跨 `.await` 持锁）；
    - 实现 `Frontend`：
      - `name(&self) -> &str`
      - `run(&self, cancel, inbound)`：获取 `push_rx` 锁后循环 `tokio::select! { biased; () = cancel.cancelled() => return Ok(()), msg = rx.recv() => ... }`；收到消息后同样以 `tokio::select! { biased; () = cancel.cancelled() => return Ok(()), res = inbound.send(msg) => ... }` 推送至 `inbound`（`inbound` 关闭或 `cancel` 触发均干净返回 `Ok(())`）；
      - `send(&self, _cancel, conv, reply)`：记录 `(conv.clone(), reply)`，若启用了自定义 writer 则写出 `[{conv}] {text}\n`，返回 `Ok(())`；
    - 测试观测与注入方法：`pub fn push(&self, msg: Inbound) -> Result<(), String>`、`pub fn sent(&self) -> Vec<(ConvID, Reply)>`、`pub fn clear_sent(&self)`。
- [x] 新增 `crates/arbitrate-surfaces/tests/controlplane_fake.rs`：覆盖 `frontend_test.go` 全部 4 项契约（端口最小契约、`ConvID` 构造/多冒号 split/非法拒收/JSON 往返、跨前端同 native ID 零碰撞映射）以及 `FakeFrontend` 默认名、启动前/运行中并发 `push`、`cancel` 立即干净退出、静默默认与 `sent()` 顺序记录。

### T2 `arbitrate-surfaces::controlplane::bindings` — 会话→项目绑定持久化存储

- [x] 新增 `crates/arbitrate-surfaces/src/controlplane/bindings.rs`（对齐 `internal/controlplane/bindings.go:1-260` 与 [docs/m2-state-schema.md §13](../../m2-state-schema.md#13-远程控制面存储m5)）：
  - **常量与类型**：
    - `pub const BINDINGS_SCHEMA_VERSION: u32 = 1;`
    - `pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;`（默认 `arbitrate_state::atomic::unix_now_secs`）
    - ```rust
      #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
      pub struct Binding {
          pub conv_id: ConvID,
          #[serde(rename = "project_abs_path")]
          pub project_path: String,
          #[serde(default, skip_serializing_if = "String::is_empty")]
          pub session_id: String,
          #[serde(default, skip_serializing_if = "is_false")]
          pub yolo: bool,
          pub updated_at: i64,
      }
      ```
    - 磁盘包装结构（严格 §13 单对象）：
      ```rust
      #[derive(Debug, Clone, Serialize, Deserialize)]
      struct BindingsFile {
          schema_version: u32, // 故意不加 serde(default)：缺失必报错
          bindings: Vec<Binding>,
      }
      ```
    - 错误枚举 `#[derive(Debug)] pub enum BindingStoreError`（实现 `Display` + `std::error::Error`）：
      - `NotFound(ConvID)`
      - `InvalidInput(String)`（空 `project_path` 等写入校验错误）
      - `ResolvePaths(String)`（`Paths::resolve` 失败）
      - `Corrupt { path: PathBuf, detail: String }`（缺失/未知 `schema_version != 1`、空文件、裸数组、JSON 语法/字段类型错误、空 `project_abs_path`、非法 `conv_id`、重复 `conv_id`）
      - `Io { path: PathBuf, source: std::io::Error }`
  - **存储接口 `pub struct BindingStore`**（进程内 `std::sync::Mutex<()>` 串行化全部读改写，绝不引入跨进程锁）：
    - `pub fn open() -> Result<Self, BindingStoreError>`：通过 `arbitrate_core::paths::Paths::resolve()?.serve_bindings()` 解析 `~/.arbitrate/serve/bindings.json`；**懒初始化**——不创建父目录与文件；
    - `pub fn open_at(path: impl Into<PathBuf>) -> Self` 与 `pub fn with_clock(self, clock: ClockFn) -> Self`；
    - `pub fn path(&self) -> &Path`；
    - `pub fn get(&self, conv: &ConvID) -> Result<Binding, BindingStoreError>`：文件不存在返回 `Err(NotFound)`，不建目录/不写盘；
    - `pub fn list(&self) -> Result<Vec<Binding>, BindingStoreError>`：文件不存在返回 `Ok(vec![])`；存在时返回按 `conv_id` 字典序稳定排序的快照；
    - `pub fn put(&self, mut binding: Binding) -> Result<(), BindingStoreError>`：
      - 校验 `binding.project_path.is_empty()` 返回 `InvalidInput`（与 `bindings.go:132` 及 `m2-state-schema.md:561` 一致）；
      - 持锁读盘（若原文件损坏返回 `Corrupt` 且**绝不覆写原文件**）、戳记 `binding.updated_at = (self.clock)()`、upsert 按 `conv_id` 排序，经 `ensure_dir_0700(parent)` + `serde_json::to_vec_pretty`（末尾加 `\n`）+ `write_atomic_0600(&self.path, &bytes)` 原子落盘；
    - `pub fn delete(&self, conv: &ConvID) -> Result<(), BindingStoreError>`：持锁读盘，未命中返回 `Err(NotFound)`（不写盘）；命中移除后原子写回（删空最后一条时写回 `{"schema_version":1,"bindings":[]}\n`）。
  - **严格解析校验（`load_locked`）**：
    - `ErrorKind::NotFound` → 空 `BTreeMap`；
    - 其余读错误 → `BindingStoreError::Io`；
    - `serde_json::from_slice::<BindingsFile>(&bytes)` 失败 → `Corrupt`（自动拒绝 0 字节空文件、裸 JSON 数组 `[]`、损坏语法、非法 `conv_id`、字符串 `updated_at` 等）；
    - `file.schema_version != BINDINGS_SCHEMA_VERSION` → `Corrupt`；
    - 遍历 `file.bindings`：若 `b.project_path.is_empty()` 或 `map.insert(b.conv_id.clone(), b).is_some()`（重复 `conv_id`）→ `Corrupt`。
- [x] 新增 `crates/arbitrate-surfaces/tests/controlplane_bindings.rs`（纯 `std` RAII `TempDir`，零 `unsafe`）：覆盖 §3 全部 14 项 `bindings_test.go` 场景：
  - 空库不建目录/不写盘、`Put`/`Get`/`List`/`Delete` 完整往返与重启重读、`Put` upsert 清空 `session_id` 并通过注入 `ClockFn` 推进 `updated_at`、`Yolo` 持久与 `skip_serializing_if` 省略、空路径 `InvalidInput`、`Delete` 缺失返 `NotFound`、Unix `0700`/`0600` 权限与无 `.tmp` 残留、并发 `Put` 原子写无损坏、字典序稳定列表；
  - `open()` 路径解析采用仓库既有 `--exact` 子进程自重入模式（同 [rpc_assets.rs:567-642](../../../crates/arbitrate-surfaces/tests/rpc_assets.rs#L567-L642)）：子进程 1 注入 `SEEK_HOME=<tmp>` 验证落盘 `<tmp>/serve/bindings.json` 且懒建目录；子进程 2 不设 `SEEK_HOME`（仅设临时 `HOME`/`USERPROFILE` 并预埋旧 `~/.seek/serve/bindings.json`）验证仅读写 `~/.arbitrate/serve/bindings.json` 且绝不触碰 `~/.seek`（零 `unsafe set_var`）；
  - Rust §13/`D09` 硬报错矩阵（覆盖 4 项上游损坏锚点 + `schema_version` 缺失/`0`/`2` + 空 `project_abs_path`）：`get`/`list`/`put`/`delete` 均返回 `BindingStoreError::Corrupt` 且断言磁盘原始损坏字节零改动。

### T3 `arbitrate-surfaces::controlplane::executor` — 子进程调度、单任务内联流式折叠、单次自愈与跨平台进程树清理

- [x] 新增 `crates/arbitrate-surfaces/src/controlplane/executor.rs`（对齐 `internal/controlplane/executor.go:1-565`、`executor_{unix,windows}.go` 并采用 [bgjob/capture.rs:101-149](../../../crates/arbitrate-tools/src/bgjob/capture.rs#L101-L149) 的单任务内联并发排空架构）：
  - **权威常量与公开类型**：
    - `pub const DEFAULT_EXEC_MAX_PARALLEL: usize = 4;`
    - `pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(10 * 60);`
    - `pub const EXEC_KILL_WAIT_GRACE: Duration = Duration::from_secs(5);`
    - `const STDERR_TAIL_CAP: usize = 64 * 1024;`（尾保留环形/截断上限）
    - `const ERR_DETAIL_TAIL_BYTES: usize = 400;`
    - ```rust
      #[derive(Debug, Clone, PartialEq, Eq)]
      pub struct ExecRequest {
          pub conv: String,
          pub dir: PathBuf,
          pub session_id: String,
          pub message: String,
          pub yolo: bool,
      }

      #[derive(Debug, Clone, Default, PartialEq, Eq)]
      pub struct ExecResult {
          pub reply: String,
          pub session_id: String,
          pub attempts: usize,
          pub context_reset: bool,
      }

      #[derive(Debug, Clone, Default)]
      pub struct ExecutorConfig {
          pub binary: PathBuf,               // 空则回退 PathBuf::from("arbitrate")
          pub timeout: Duration,             // ZERO 则回退 DEFAULT_EXEC_TIMEOUT
          pub max_parallel: usize,           // 0 则回退 DEFAULT_EXEC_MAX_PARALLEL (4)
          pub kill_grace: Duration,          // ZERO 则回退 EXEC_KILL_WAIT_GRACE (5s)
          pub env: Vec<(String, String)>,    // 覆盖到继承环境上的附加键值
      }
      ```
    - 错误类型 `#[derive(Debug, Clone, PartialEq, Eq)] pub enum ExecutorError`（实现 `Display` + `std::error::Error`）：
      - `InvalidRequest(String)`（空 `conv`、空 `dir`、空白 `message`、或含嵌入 `'\0'` / 非法 env 键）
      - `Cancelled`（`Display`: `"controlplane: arbitrate run cancelled"`）
      - `Timeout(Duration)`（`Display`: `"controlplane: arbitrate run timed out after ..."`）
      - `Spawn { binary: PathBuf, detail: String }`（`Display` 必含 `binary.display()`，对齐 `TestExecutor_MissingBinary`，**永不重试**）
      - `Incomplete { exit_desc: String, lines: usize, detail: String }`（`detail` 优先取 `out.err_line`，为空时回退 `tail_utf8(&stderr, 400).trim()`）
      - `Failed { exit_desc: String, detail: String }`（`detail` 取 `tail_utf8(&stderr, 400).trim()`，**不重试**）
  - **公开方法与并发不变量**：
    - `pub fn new(cfg: ExecutorConfig) -> Self`
    - `pub fn max_parallel(&self) -> usize`
    - `pub async fn run(&self, cancel: CancelSignal, req: ExecRequest) -> Result<ExecResult, ExecutorError>`（直接委托 `self.run_stream::<fn(RunEvent)>(cancel, req, None)`，保证与 `RunStream(None)` 逐字节等价）
    - `pub async fn run_stream<F>(&self, cancel: CancelSignal, req: ExecRequest, emit: Option<F>) -> Result<ExecResult, ExecutorError> where F: FnMut(RunEvent) + Send`（**无需 `'static` 约束**，支持借用局部变量的闭包）
    - `pub async fn run_stream_with<F, Fut>(&self, cancel: CancelSignal, req: ExecRequest, mut on_event: F) -> Result<ExecResult, ExecutorError> where F: FnMut(RunEvent) -> Fut + Send, Fut: Future<Output = ()> + Send`：
      - 提取私有辅助 `run_acquired(...)` 在已持有 `(ConvGuard, OwnedSemaphorePermit)` 的前提下执行自愈循环；
      - `run_stream_with` **先**校验请求并获取 `ConvGuard` 与全局信号量许可，**再**在持锁范围内以 `tokio::join!(attempt_loop, drain_fut)` 并发驱动子进程尝试（通过 `mpsc::unbounded_channel<RunEvent>` 同步发出只读事件副本，在 `attempt_loop` 结束时确定性 `drop(ev_tx)`）与顺序异步消费 `drain_fut`（FIFO `.await` `on_event(ev)`）；
      - 由此同时保证：① 运行中实时按 FIFO 推送；② 回调完全只读隔离不污染 `ExecResult`；③ **`ConvGuard` 与全局许可在 `drain_fut` 彻底排空所有尾事件（含 `agent_end`）之后才释放**，杜绝同 conv 下一条消息的 `agent_start` 与前一条消息的 `agent_end` 在 `StreamSender` 上交错。
  - **输入校验与 Windows `CreateProcessW` 安全前置防线**：
    - 在进入门控前同步校验：`req.conv.is_empty()`、`req.dir.as_os_str().is_empty()`、`req.message.trim().is_empty()` 返 `InvalidRequest`；
    - 拒绝 `binary`、`dir`、`message`、`session_id` 及 `cfg.env` 键值中出现嵌入 `'\0'`，并拒绝 `cfg.env` 键为空或含 `'='`（防止远程不可信输入在 Windows `CreateProcessW` 处静默截断 `--json --no-cron-tick` 参数），一律返回非重试错误 `InvalidRequest`。
  - **双层并发控制（严格顺序：先 conv 锁，后全局槽位）**：
    - `convs: std::sync::Mutex<HashMap<String, ConvEntry>>`（其中 `struct ConvEntry { sem: Arc<tokio::sync::Semaphore>, waiters: usize }`，容量 `1`）；
    - `acquire_conv(&self, cancel: &CancelSignal, conv: &str)`：短锁获取或创建 `ConvEntry` 并 `waiters += 1`，构造 `ConvWaitGuard`（RAII 守卫在释放、取消或 panic 时短锁递减 `waiters`，仅在 `waiters == 0 && Arc::ptr_eq(&entry.sem, &sem)` 时删除条目防泄漏；在 `ConvGuard` 结构体字段顺序中将 `_permit` 声明在 `_wait_guard` 之前，确保先释放信号量许可再递减 `waiters`，对齐 `executor.go:152-154`），锁外以 `tokio::select! { biased; () = cancel.cancelled() => Err(Cancelled), permit = sem.clone().acquire_owned() => Ok(...) }` 获取独占许可；
    - 获取 conv 许可后再获取全局 `Arc<tokio::sync::Semaphore>`（容量 `cfg.max_parallel`），同样以 `biased` `select!` 响应 `cancel.cancelled()`，确保排队中的同 conv 消息绝不占用全局槽位。
  - **单次尝试 `attempt` — 单任务内联并发排空（零 `tokio::spawn` 读任务、零 64 KiB 管道死锁）**：
    - 入口先检查 `if cancel.is_cancelled() { return Err(ExecutorError::Cancelled); }`（收窄拿锁后到 `spawn` 前的取消窗口，对齐 `bgjob/capture.rs:77`）；
    - 零 shell 参数：`["-p", &req.message, "--json", "--no-cron-tick"]`，`resume && !req.session_id.is_empty()` 时追加 `["-resume", &req.session_id]`，`req.yolo` 时追加 `["--yolo"]`；
    - 通过 `ProcessTree::spawn_with_overrides(&SpawnSpec { program: cfg.binary, args, cwd: Some(req.dir), env: None }, &cfg.env)` 启动；启动失败若 `error.uncleaned` 为 `Some(mut t)` 先尽力 `tokio::time::timeout(cfg.kill_grace, t.terminate_and_verify_reap()).await`，立即返回 `retryable = false` + `ExecutorError::Spawn`；
    - **字节级无上限行解析器 `LineAccumulator`**：内部缓冲 `Vec<u8>` 承接 `stdout.consume(|chunk| ...)` 的 8 KiB 原始字节块（杜绝多字节 UTF-8 跨块劈裂与 64 KiB 截断上限，200 KiB+ `tool_end.result` 完整通过），按 `b'\n'` 切行，去尾 `b'\r'`，跳过空行，以 `serde_json::from_slice::<RunEvent>(line)` 解析（非法 JSON 或 `ev.kind.is_empty()` 静默跳过，不计 `lines`、不触发 `emit`）；合法 `RunEvent` 先折叠进 `SeekOutcome`（`lines += 1`；`kind == "text_delta" && !reasoning` 追加 `reply`；`kind == "agent_end"` 置 `saw_agent_end = true` + `session_id`；`kind == "error"` 记录 `err_line`），随后立即就地调用 `if let Some(cb) = emit.as_mut() { cb(ev); }`；EOF 时调用 `finish(...)` 刷出无尾换行的末行；
    - **`stderr` 尾保留缓冲 `TailBuf`**：受 `STDERR_TAIL_CAP`（64 KiB）有界约束，超出时从头部丢弃旧字节仅保留末尾，保证 `tail_utf8(&stderr, 400)` 永不因首部噪声丢掉尾部报错，且 `tail_utf8` 按 UTF-8 字符边界向前对齐绝不 panic；
    - **并发轮询与优雅/强制收口（对齐 `bgjob/capture.rs:100-154`）**：
      - 在独立词法块 `{ ... }` 内构造 `let mut drain = pin!(async { let (r1, r2) = tokio::join!(stdout_fut, stderr_fut); r1.and(r2) });`（其中 `stdout_fut` 与 `stderr_fut` 分别内联调用 `PipeReader::consume`，**不产生任何后台读任务**，块结束时自动释放对 `line_acc`/`out`/`emit`/`stderr_buf` 的可变借用及两根管道读句柄）；
      - 外层 `tokio::select! { biased; () = cancel.cancelled() => Outcome::Cancelled, () = &mut deadline => Outcome::TimedOut, res = run_to_exit => res }`；
      - `run_to_exit` 内联 `let mut leader = pin!(tree.wait_leader_exit());` 并 `select!` 等待 `leader` 或 `&mut drain`：若 `drain` 先 EOF（置 `drained = true`）则继续 `leader.await`；若 `leader` 先退出且 `!drained`，等待至多 `POST_KILL_PIPE_DRAIN_GRACE` 令 `&mut drain` 自然排空；
      - **正常退出分支**：将 `wait_leader_exit()` 的 `Result<i32, BgJobError>` 统一归类为 `(exit_failed, exit_desc)`（`Ok(0)` → `(false, "")`、`Ok(code)` → `(true, format!("exit status {code}"))`、`Err(e)` → `(true, e.to_string())`，对齐 Go `waitErr != nil`）；管道读取 `io::Error` 仅记 stderr 不覆盖 `saw_agent_end` / `exit_failed` 权威判定；无条件调用 `tokio::time::timeout(cfg.kill_grace, tree.terminate_and_verify_reap()).await`（在 Unix 上回收 `waitid(WNOWAIT)` 的 leader 并杀灭残余孙进程，在 Windows 上确认 Job Object 0 活跃进程）；若仍 `!drained`，在词法块内再给一次 `POST_KILL_PIPE_DRAIN_GRACE` 排空；退出词法块释放 `drain` 借用后调用 `line_acc.finish(&mut out, &mut emit)` 刷出任何残余半行；
      - **取消或超时分支**：立即调用 `tokio::time::timeout(cfg.kill_grace, tree.terminate_and_verify_reap()).await` 杀灭整棵进程树，随后直接退出词法块释放 `drain` 与两根管道读句柄（零孤儿任务）；严格按 `if cancel.is_cancelled()` 区分 `ExecutorError::Cancelled` 与 `ExecutorError::Timeout(cfg.timeout)`，均 `retryable = false`。
  - **单次自愈重试判定（精确对齐 `executor.go:266-286, 408-435`）**：
    - `out.saw_agent_end == true` → 成功（即使 `exit_failed == true` 也按契约抢救返回 `Ok(ExecResult)`）；
    - 否则 `retryable = out.lines > 0 || (resume && exit_failed)`；
    - 仅首轮 `retryable == true` 时执行第 2 次尝试：`resume = false`，`res.attempts = 2`，`res.context_reset = !req.session_id.is_empty()`（首轮无 `session_id` 时即使 mid-run 重试，`context_reset` 仍为 `false`）；第 2 次失败直接返回第 2 次错误。
- [x] 在 `crates/arbitrate-surfaces/src/controlplane/executor.rs` 内新增 `#[cfg(test)] mod tests` 白盒单测：直接覆盖上游 `TestParseSeekJSONL` 全部 6 项子用例（`happy stream`、`crlf tolerated`、`malformed line skipped`、`error line captured`、`empty`、`agent_end without session id`），以及 `LineAccumulator` 跨 8 KiB 分块多字节 UTF-8、`TailBuf` 64 KiB 尾保留与 `tail_utf8` 多字节安全截断。
- [x] 新增 `crates/arbitrate-surfaces/tests/cp_stub/mod.rs`（纯 Rust、零 `unsafe`、跨平台 Linux/macOS/Windows 共享辅助）：
  - 自重入替身入口 `maybe_run_stub()`：拦截 `args[1] == "-p"` 与 `args[1] == "--cp-stub-grandchild"`；
  - 支持环境变量模式：`CP_STUB_DIR`、`CP_STUB_MODE`（`happy`、`miderr`、`badid`、`hang_tree`、`partial_exit0`、`bare_end`、`stream_batches`、`stream_longline`、`first_turn_boot_fail`、`nonzero_agent_end`）、`CP_STUB_FAIL_FIRST`、`CP_STUB_SLEEP_MS`、`CP_STUB_HOLD_ADDR`；
  - **`hang_tree` 跨平台孙进程存活验证（纯 `std` TCP 哨兵，零 `unsafe`、零 `libc`）**：父测试绑定 `TcpListener::bind("127.0.0.1:0")` 并经 `ExecutorConfig.env` 传入 `CP_STUB_HOLD_ADDR`；stub 进程与其拉起的 `--cp-stub-grandchild` 孙进程各自 `TcpStream::connect(addr)` 并阻塞读保持连接；取消用例在 `accept` 两条连接后（100% 确定父子均已存活，零 `sleep` 竞态）才触发取消；超时用例与 `ex.run` 并发 `accept` 两条连接并给予充足超时余量（如约 1.5–2s）防止慢速 Windows CI 未连上即超时；随后均断言两条连接在有界超时内双双收到 EOF/reset（Linux/macOS/Windows 三平台原生同等验证）；
  - `stream_batches` 模式对齐上游 `executor_test.go`（含约 400ms 中间停顿、非法 `"not json"` 干扰行、`reasoning_delta` 与 10 条合法事件）；`bare_end` 模式输出无文本无 `session_id` 的 `{"type":"agent_end","turns":0}`；`stream_longline` 模式输出 200 KiB+ 单行 `tool_end.result`；
  - 提供统一 `run_harness(cases)` 函数，完整兼容 `--list`、`-q`/`--quiet`、`--nocapture`、`--exact`、`--ignored`、`--test-threads=...`、`--format`、`--show-output` 及子串过滤，供 `controlplane_executor.rs` 与 `controlplane_router.rs` 共用。
- [x] 新增 `crates/arbitrate-surfaces/tests/controlplane_executor.rs`（在 `crates/arbitrate-surfaces/Cargo.toml` 声明 `[[test]] name = "controlplane_executor" harness = false`）：逐项覆盖 §3 其余 22 项 `executor_test.go` 黑盒集成用例 + 非零退出含 `agent_end` 抢救 + 嵌入 `'\0'` 参数拒收 + `run_stream_with` 异步 FIFO 及跨 run 顺序不交错验证。

### T4 `arbitrate-surfaces::controlplane::router` — 去重、过滤、5 条指令、执行与播报端口

- [x] 新增 `crates/arbitrate-surfaces/src/controlplane/router.rs`（对齐 `internal/controlplane/router.go:1-522`）：
  - **解耦播报端口（为 Plan 7 `Speaker` 预留，与上游 `speaker.go:239 Speak(ctx, conv, text)` 1:1 对齐）**：
    ```rust
    pub trait ReplySpeaker: Send + Sync {
        fn speak<'a>(
            &'a self,
            cancel: CancelSignal,
            conv: &'a ConvID,
            text: &'a str,
        ) -> BoxFuture<'a, Result<(), String>>;
    }
    ```
  - **配置与结构体**：
    - `pub const DEFAULT_DEDUP_CAPACITY: usize = 1024;`
    - `pub const UNBOUND_HINT: &str = "该会话还没绑定项目。先发 /bind <项目路径>（目录必须存在），或 /projects 看候选。";`
    - ```rust
      #[derive(Default, Clone)]
      pub struct RouterConfig {
          pub projects: Vec<String>,
          pub yolo: bool,
          pub dedup_capacity: usize, // 0 → DEFAULT_DEDUP_CAPACITY (1024)
          pub speaker: Option<Arc<dyn ReplySpeaker>>,
          pub home_dir: Option<PathBuf>, // None → std::env::home_dir()；供测试注入（零 unsafe set_var）
      }
      ```
    - `pub struct Router`：持有 `fronts: HashMap<String, Arc<dyn Frontend>>`、`store: Arc<BindingStore>`、`exec: Arc<Executor>`、`cfg: RouterConfig`、`dedup: EventDedup`、`next_run_id: AtomicU64`、`active: std::sync::Mutex<HashMap<ConvID, Vec<TrackedRun>>>`；
    - **`EventDedup`**：纯安全 O(1) 索引式侵入双向链表（`Vec<Node>` + `HashMap<String, usize>`，`capacity == 0` 自动回退 `DEFAULT_DEDUP_CAPACITY`），零 `unsafe`、零新增依赖，受同步 `std::sync::Mutex` 保护且不跨 `.await` 持锁；
    - `TrackedRun { id: u64, cancel: CancelSource }` + RAII `Drop` 注销守卫（按 `id` 精准移除，且某 `ConvID` 列表变空时同步 `active.remove(&conv)` 防止长运行内存泄漏）；
    - `pub fn new(fronts: Vec<Arc<dyn Frontend>>, store: Arc<BindingStore>, exec: Arc<Executor>, cfg: RouterConfig) -> Self`
    - `pub async fn handle(&self, cancel: CancelSignal, msg: Inbound)`
  - **跨平台纯词法路径规范化与 `~` 展开**：
    - `abs_clean(path: &Path) -> io::Result<PathBuf>`：先调用 `std::path::absolute(path)?`（Rust 1.79+ 稳定、正确处理 Windows 盘符相对路径如 `C:foo` 且**绝不解引用 symlink 也不加 `\\?\` 前缀**），再按 `Path::components()` 词法折叠 `.` / `..`（保留 `Prefix` 与 `RootDir` 使 `..` 永不弹出根目录/盘符）并去除尾分隔符，与上游 `filepath.Abs` 语义一致，避免 macOS `/var` → `/private/var` 与 Windows `\\?\` 前缀导致 `/projects` 的 `"  ← 当前"` 匹配失败；
    - `resolve_project_path(raw: &str, home_override: Option<&Path>) -> Result<String, String>`：识别 `~`、`~/`（Windows 同步识别 `~\`，且绝不展开 `~foo`），对 `~/` 或 `~\` 后的后缀剥离前导 `/`（Windows 同步剥离 `\`）再 `home.join(rest)`（保证 `~//proj` 与 Go `filepath.Join` 一致落于 `home` 下而非覆盖为根路径）；按 `home_override` 优先、`std::env::home_dir()` 兜底展开，经 `abs_clean` 绝对化后用 `std::fs::metadata` 校验目录存在（`"目录不存在：{abs}"`）且 `is_dir()`（`"不是目录：{abs}"`）；`/projects` 候选比对同样调用 `abs_clean` 匹配 `bound.project_path`。
  - **严格按 §4 生命周期顺序执行**：
    1. **EventID 有界 LRU 去重**：非空 `msg.event_id` 经 `dedup.first_sighting(&msg.event_id)`（空 `event_id` 永不去重），重复静默丢弃；
    2. **`DirectAt` 过滤**：`!msg.direct_at` 静默丢弃；
    3. **输入校验**：`msg.text.trim().is_empty()` 记 stderr 诊断并静默丢弃（`ConvID` 合法性已在 `ConvID::new`/`ConvID::parse` 构造期保证）；
    4. **指令 / 普通消息分流**：`cut_command(&msg.text)` 按首个 `' '` 切分并对参数部分执行 `.trim()`（对齐 `router.go:155`），首词以 `'/'` 开头且字节长度 `>= 2` 路由为指令（孤立 `"/"` 视为普通提示词）：
       - `/bind <path>`：空参回复用法；`resolve_project_path` 失败回复 `"绑定失败：{err}"`；读取旧绑定保留 `yolo` 时严格区分：`Ok(old)` 沿用 `old.yolo`、`Err(NotFound)` 视为 `yolo = false`、`Err(Corrupt { .. })` 直接回复 `"读取绑定失败：{err}"` 且**绝不覆写**、`Err(Io { .. })` 进入 `put_binding` 统一由写入路径报错 `"写入绑定失败：{err}"`（确保跨 Unix/Windows 与上游 `TestRouter_StoreFailuresSurfaceAsReplies` 一致）；成功后回复确认；
       - `/switch <path>`：空参回复用法；读现有绑定区分 `NotFound` → 回复 `UNBOUND_HINT`、`Corrupt`/`Io` → 回复 `"读取绑定失败：{err}"`；已绑定时校验目录、保留 `yolo`、清空 `session_id`、写盘并回复切换确认；
       - `/new`：读现有绑定区分 `NotFound` → 回复 `UNBOUND_HINT`、`Corrupt`/`Io` → 回复 `"读取绑定失败：{err}"`；已绑定保留 `project_path` 与 `yolo`、清空 `session_id`、写盘并回复确认；
       - `/projects`：列出 `cfg.projects`（空时打印未配置提示）；读绑定区分 `Ok(b)` 标 `"  ← 当前"` + `"当前绑定：..."`、`Err(NotFound)` 打印 `"当前未绑定，/bind <路径> 绑定。"`、`Err(Corrupt | Io)` 打印 `"读取绑定失败：{err}"`（绝不将损坏存储误报为未绑定）；
       - `/cancel`：**绕过 `Executor` 门控**直接 `active.remove(&msg.conv)` 取出全部运行中/排队中的 `TrackedRun`：为空回复 `"当前没有正在运行的任务。"`；非空逐一触发 `cancel.cancel()`，1 条回复 `"已中断 当前 run。"`，多条回复 `"已中断 N 个排队/运行中的任务。"`；
       - 未知 `/<other>`：回复 `"未知指令 /<other>。可用：/bind <项目路径> · /projects · /switch <项目路径> · /new · /cancel"`；
    5. **普通提示词执行**：
       - 读绑定：`NotFound` 回复 `UNBOUND_HINT`；`Corrupt`/`Io` 回复 `"读取绑定失败：{err}"`；
       - `let (run_source, run_cancel) = cancel.child();` 注册到 `active[conv]` 并由 RAII `Drop` 守卫注销；
       - 构造 `ExecRequest { conv: msg.conv.as_str().to_owned(), dir: PathBuf::from(&binding.project_path), session_id: binding.session_id.clone(), message: msg.text, yolo: self.cfg.yolo || binding.yolo }`；
       - 若来源前端 `fe.stream_sender()` 返回 `Some(ss)`，走 `exec.run_stream_with(run_cancel.clone(), req, |ev| ...)` 将每个 `RunEvent` 顺序异步 `ss.send_stream(cancel.clone(), &msg.conv, ev).await`（传 handler `cancel` 而非 `run_cancel`，对齐 `router.go:398`，best-effort 失败记 stderr 不中止 run）；否则走 `exec.run(run_cancel.clone(), req).await`；
       - 错误回复区分：`run_cancel.is_cancelled() && !cancel.is_cancelled()` → `"run 已中断。"`，否则 → `"run 失败：{err}"`；
       - 成功写回：`!res.session_id.is_empty() && res.session_id != binding.session_id` 时写回 `store.put`（失败仅记 stderr，绝不吞掉已生成的回答）；`res.session_id.is_empty()` 时保留原 `binding.session_id`；
       - 最终回复：`res.reply.trim().is_empty()` 替换为 `"（本次运行没有文本输出）"`；经 `reply(cancel, &msg.conv, &text)` 按 `conv.frontend_name()` 查前端（未注册则记 stderr 静默丢弃、不 panic、不串发）调用 `fe.send(cancel, conv, Reply { text })`（best-effort 记 stderr），**随后**（绝不在 `send` 之前）若 `cfg.speaker` 为 `Some(sp)` 调用 `sp.speak(cancel, conv, text).await`（best-effort 记 stderr，音频失败绝不影响文本送达）。
- [x] 在 `crates/arbitrate-surfaces/src/controlplane/router.rs` 内新增 `#[cfg(test)] mod tests` 白盒单测：直接覆盖上游 `TestEventDedup_LRUEvictionAndTouch`（含 `capacity == 0` 兜底、`capacity == 1` 及侵入式链表头/中/尾刷新与淘汰），以及 `cut_command`、`abs_clean`（含 `.`/`..`/尾斜杠与 Windows 盘符路径）和 `resolve_project_path`（含 `~`、`~/`、`~//proj`、`~foo` 不展开）边界单测。
- [x] 新增 `crates/arbitrate-surfaces/tests/controlplane_router.rs`（在 `crates/arbitrate-surfaces/Cargo.toml` 声明 `[[test]] name = "controlplane_router" harness = false`，共用 `tests/cp_stub/mod.rs` 的 `maybe_run_stub` 与 `run_harness` 完整支持 `-q`/`--list`/`--exact` 等参数，零 `unsafe`）：逐项覆盖 §3 其余 24 项 `router_test.go` 黑盒集成用例 + `ReplySpeaker` 顺序与失败隔离测试 + `/cancel` 排队与跨 conv 隔离测试 + `BindingStoreError::Corrupt` 下 `/bind`/`/switch`/`/new`/`/projects`/prompt 硬报错不覆写测试。

### T5 `arbitrate-surfaces::controlplane::serve` — 多前端扇入、三阶段优雅排空与 `ExitCode` 0/1/2

- [x] 新增 `crates/arbitrate-surfaces/src/controlplane/serve.rs`（对齐 `internal/controlplane/serve.go:1-305`）：
  - **常量、端口与错误契约**：
    - `pub const DEFAULT_SERVE_QUEUE_DEPTH: usize = 64;`
    - `pub const DEFAULT_SERVE_DRAIN_WAIT: Duration = Duration::from_secs(10);`
    - `pub const DEFAULT_SERVE_HANDLER_GRACE: Duration = Duration::from_secs(5);`
    - `pub const EXIT_CLEAN: i32 = 0;`
    - `pub const EXIT_DRAIN_INCOMPLETE: i32 = 1;`
    - `pub const EXIT_FRONTENDS_DOWN: i32 = 2;`
    - ```rust
      pub trait ServeSource<M: Send + 'static>: Send + Sync {
          fn name(&self) -> &str;
          fn run<'a>(
              &'a self,
              cancel: CancelSignal,
              inbound: mpsc::Sender<M>,
          ) -> BoxFuture<'a, Result<(), FrontendError>>;
      }

      // 仅提供 Arc<dyn Frontend> 零适配实现（不加冲突的 blanket impl<T> for Arc<T>）
      impl ServeSource<Inbound> for Arc<dyn Frontend> { ... }
      ```
    - ```rust
      #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
      pub struct ServeConfig {
          pub queue_depth: usize,        // 0 → 64
          pub drain_wait: Duration,      // ZERO → 10s
          pub handler_grace: Duration,   // ZERO → 5s
      }
      ```
    - 错误枚举 `#[derive(Debug, Clone, PartialEq, Eq)] pub enum ServeError`（实现 `Display` + `std::error::Error`）：
      - `NoFrontends(String)`（空列表、空名、重名防串台）
      - `FrontendsDown`（最后一个存活前端在 `serve_cancel` 仍存活时因错误或 panic 退出，且随后排空与收尾成功；正常 `Ok(())` 退出或取消后退出不触发）
      - `DrainIncomplete`（`drain_wait` 或 `handler_grace` 超时导致在途工作未完整排空）
      - `FrontendsDownAndDrainIncomplete`（全部前端异常退出**且**随后排空/收尾超时）
      - `Other(String)`（通用非前端类故障，供 Plan 7 装配失败与 `exit_code` 全覆盖表使用）
    - **单一权威退出码映射**：
      ```rust
      pub fn exit_code(err: Option<&ServeError>) -> i32 {
          match err {
              None => EXIT_CLEAN,
              Some(
                  ServeError::DrainIncomplete
                  | ServeError::FrontendsDownAndDrainIncomplete
                  | ServeError::Other(_),
              ) => EXIT_DRAIN_INCOMPLETE,
              Some(ServeError::NoFrontends(_) | ServeError::FrontendsDown) => EXIT_FRONTENDS_DOWN,
          }
      }
      ```
  - **监督器实现与零竞态关闭语义**：
    - 签名：`pub async fn serve<M, S, H, Fut>(cancel: CancelSignal, sources: Vec<S>, handle: H, cfg: ServeConfig) -> Result<(), ServeError> where M: Send + 'static, S: ServeSource<M> + 'static, H: Fn(CancelSignal, M) -> Fut + Send + Sync + 'static, Fut: Future<Output = ()> + Send + 'static`；
    - 启动前置校验：拒绝 `sources.is_empty()`、空 `s.name()` 或重复 `s.name()`，统一返回 `Err(ServeError::NoFrontends(...))`（`exit_code == 2`）；
    - **双独立取消域 + RAII `Drop` 守卫**（对齐 `serve.go:165-168` `defer`）：
      - `let (stop_ingress, serve_cancel) = cancel.child();` 并以 `stop_ingress = Arc::new(stop_ingress)` 供主任务 `CancelOnDrop` 与各前端退出守卫安全共享（`CancelSource::cancel(&self)` 接收 `&self`）；
      - `let (cancel_handlers, handler_cancel) = CancelSource::new();`（**刻意不继承 `cancel` / `serve_cancel`**，确保排空与首轮 `handler_grace` 期间在途 handler 保持存活）；
      - 两者均由局部 RAII `CancelOnDrop` 守卫托管，确保 `serve()` future 被丢弃或提前返回时可靠触发取消；
    - **`FrontendExitGuard` + `tx_guard` 严格 happens-before（消除全前端崩溃误返 `Ok(())` 与正常关闭误返 `FrontendsDown` 两类竞态）**：
      - 每个前端 `tokio::spawn` 同时拿走两份克隆：`fe_tx = tx.clone()`（移入 `s.run(fe_cancel.clone(), fe_tx)`）与保活守卫 `tx_guard = tx.clone()`（存放在 `FrontendExitGuard` 结构体中）；主协程在启动全部前端后立即 `drop(tx)`；
      - `FrontendExitGuard` 初始化 `failed = true`（确保前端任务意外 panic 也被视作崩溃）；当 `s.run(fe_cancel.clone(), fe_tx).await` 正常返回 `res` 时，先调用 `guard.record(res)`：若 `res` 为 `Err(err)` 且 `!fe_cancel.is_cancelled()` 则向 stderr 记录诊断并保持 `failed = true`，若 `res` 为 `Ok(())` 则置 `failed = false`；
      - 在 `FrontendExitGuard::drop` 中严格按序执行（**先更新状态，后释放 `tx_guard`**）：
        1. `let remaining = self.alive.fetch_sub(1, Ordering::AcqRel) - 1;`（无条件对每次前端退出递减，无论 `Ok`/`Err`/panic）；
        2. `if self.failed && !self.fe_cancel.is_cancelled() && remaining == 0 { self.all_frontends_down.store(true, Ordering::Release); self.stop_ingress.cancel(); }`（严格对齐 `serve.go:183-193`：取消停机、`TestServe_AlreadyCancelledCtx` 预取消或有限前端正常返回 `Ok(())` 绝不触发 `FrontendsDown`）；
        3. 最后显式 `drop(self.tx_guard.take())`；
      - 由此 `rx.recv().await == None` 严格 happens-after 全部前端状态写入完成，主协程读取 `all_frontends_down.load(Ordering::Acquire)` 既永不漏判 `FrontendsDown`，也绝不误毒化干净停机；
    - **零丢唤醒 Handler 完成追踪（`mpsc` 令牌模式）**：
      - 创建 `let (done_tx, mut done_rx) = mpsc::channel::<()>(1);`；每次派发 handler 时将 `let _done = done_tx.clone();` 移入 `tokio::spawn`（自然结束或 panic 均自动 drop）；
      - 停止派发新消息（进入阶段 3 收尾或 `drain_wait` 超时分支）后**立即 `drop(done_tx)`**，等待所有在途 handler 归零仅需 `tokio::time::timeout(grace, done_rx.recv()).await`（`Ok(None)` 即全部完成，`Err(_)` 即超时），天然零丢唤醒、panic 安全，且超时后可立即对同一个 `done_rx` 再执行第二轮 `handler_grace` 等待；
    - **稳态与三阶段优雅停机**：
      - 稳态循环：维护 `let mut rx_closed = false;`，以 `tokio::select!` 从 `rx.recv()` 派发消息直至 `rx` 返回 `None`（置 `rx_closed = true`）或 `serve_cancel.cancelled()`；
      - 阶段 1（停入站）：确保 `stop_ingress.cancel()`；
      - 阶段 2（排空 `<= drain_wait`）：若 `!rx_closed`，以 `let mut drain_deadline = pin!(tokio::time::sleep(cfg.drain_wait));` 循环 `tokio::select! { biased; () = &mut drain_deadline => ..., item = rx.recv() => ... }`（`biased` 优先检查超时，防止忽略取消且持续高频灌入的异常前端饿死 `drain_wait`；而当 `rx_closed` 已为 `true` 时直接跳过阶段 2，杜绝短超时下已关闭通道被超时分支误抢占），继续派发队列残余与晚到消息直至 `rx` 返回 `None` 或 `drain_wait` 超时；若超时：`drop(done_tx)`、`cancel_handlers.cancel()`、等待 `done_rx.recv()` 至多 `handler_grace`，按 `all_frontends_down` 返回 `FrontendsDownAndDrainIncomplete` 或 `DrainIncomplete`；
      - 阶段 3（收尾 `<= handler_grace`）：`drop(done_tx)`，等待 `done_rx.recv()` 至多 `handler_grace`：若在宽限内归零则按 `all_frontends_down` 返回 `Err(FrontendsDown)` 或 `Ok(())`；若超时则触发 `cancel_handlers.cancel()` 并再给一次 `handler_grace` 观察取消，随后无论卡死 handler 是否退出均在有界时间内（最坏 `drain_wait + 2 * handler_grace`）返回 `FrontendsDownAndDrainIncomplete` 或 `DrainIncomplete`。
- [x] 新增 `crates/arbitrate-surfaces/tests/controlplane_serve.rs`（标准 `#[tokio::test]`）：逐项覆盖 §3 全部 9 项 `serve_test.go` 用例（含 `TestServe_FanInNoCrossTalk` 同 native ID 背压无串台、`TestServe_WedgedWriterBoundedReturn` 卡死前端有界返回、`TestServe_AlreadyCancelledCtx` 预取消返回 `Ok(())`、`TestServe_AllFrontendsDownStillDrains` 先等待 `serve()` 自行返回再释放 `cancel_source` 以确定性断言 `FrontendsDown` → `2`、`TestExitCode_Mapping` 含 `Other` → `1`）+ 全前端崩溃叠加排空超时返 `FrontendsDownAndDrainIncomplete` → `1` + `Arc<dyn Frontend>` 直接驱动 `serve` 编译运行验证。

### T6 `controlplane::mod` 公共导出收口与跨模块集成闭环

- [x] 更新 [crates/arbitrate-surfaces/src/controlplane/mod.rs](../../../crates/arbitrate-surfaces/src/controlplane/mod.rs)：
  - 声明并导出 `pub mod bindings;`、`pub mod executor;`、`pub mod fake;`、`pub mod router;`、`pub mod serve;`（保留原有 `pub mod frontend;`）；
  - 集中重导出 Plan 6（`WebFrontend`）与 Plan 7（`VoiceFrontend` / `Speaker` / `servecli`）所需的稳定核心类型与函数，保持 `arbitrate_surfaces::controlplane::*` 人体工学与上游单一 `controlplane` 包一致：
    - `frontend::*`（保留既有全部 8 项导出零改动）；
    - `fake::FakeFrontend`；
    - `bindings::{BINDINGS_SCHEMA_VERSION, Binding, BindingStore, BindingStoreError, ClockFn}`；
    - `executor::{DEFAULT_EXEC_MAX_PARALLEL, DEFAULT_EXEC_TIMEOUT, EXEC_KILL_WAIT_GRACE, ExecRequest, ExecResult, Executor, ExecutorConfig, ExecutorError}`；
    - `router::{DEFAULT_DEDUP_CAPACITY, ReplySpeaker, Router, RouterConfig, UNBOUND_HINT}`；
    - `serve::{DEFAULT_SERVE_DRAIN_WAIT, DEFAULT_SERVE_HANDLER_GRACE, DEFAULT_SERVE_QUEUE_DEPTH, EXIT_CLEAN, EXIT_DRAIN_INCOMPLETE, EXIT_FRONTENDS_DOWN, ServeConfig, ServeError, ServeSource, exit_code, serve}`。
- [x] 在 `crates/arbitrate-surfaces/tests/controlplane_router.rs` 补充端到端核心闭环测试：`FakeFrontend`（带流式扩展替身）→ `serve()` 多前端扇入 → `Router::handle`（`/bind` → prompt 经真实 `Executor` 驱动 stub 子进程实时推送 `RunEvent` + 写回 `session_id` + 先 `send` 后 `speak` → `/cancel` → `cancel` 触发三阶段优雅排空退出 `exit_code == 0`），确保 5 个模块在进入 Plan 6 / Plan 7 前已真实闭环联动。

### T7 本地验收范围与交付（见 §4）

## 3. 行为覆盖记录

上游测试名为静态追溯锚点（锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`）。下表列出全部 **75 项**真实上游 `func Test*` 函数名及对应 Rust 验收场景；实施完成后将最后一列替换为实际用例路径、平台与通过结果。全部测试使用 Rust 合成数据、纯 `std` RAII 临时目录与自重入 Rust 替身，零 Go 依赖、零 `unsafe`。

| 本地 Seek 源码或同包测试（75 项上游单测 + Rust/§13/Port 补强） | 任务与 Rust 验收场景 | 实施证据 |
| --- | --- | --- |
| `internal/controlplane/frontend_test.go`（4 项：`TestFrontend_PortContract`、`TestNewConvID`、`TestConvID_Split`、`TestConvID_CrossFrontendNoCollision`）+ `internal/controlplane/fake/fake.go` | T1，已有 `crates/arbitrate-surfaces/tests/contracts.rs`（7 项契约测试）+ 新增 `crates/arbitrate-surfaces/tests/controlplane_fake.rs` 覆盖端口最小契约、`ConvID` 构造/多冒号 split/非法拒收/JSON 往返、跨前端同 native ID 零碰撞，以及 `FakeFrontend` 默认名、启动前/运行中并发 `push`、`cancel` 立即干净退出、静默默认与 `sent()` 顺序记录 | `contracts.rs`（7/7）+ `controlplane_fake.rs`（5/5），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/bindings_test.go` 正常与持久化路径（10 项：`TestOpenBindingStore_ResolvesUnderServeDir`、`TestBindingStore_MissingFileIsEmpty`、`TestBindingStore_RoundTrip`、`TestBindingStore_PutUpsertsAndStamps`、`TestBindingStore_PutValidation`、`TestBindingStore_Delete`、`TestBindingStore_ConcurrentPuts`、`TestBindingStore_FilePermissionsAndNoTmp`、`TestBindingStore_ServeDirCreatedLazily`、`TestBindingStore_NilStoreErrors`） | T2，`crates/arbitrate-surfaces/tests/controlplane_bindings.rs` 覆盖前 9 项运行行为：子进程隔离测试 `open()` 走 `SEEK_HOME` 与默认 `~/.arbitrate/serve/bindings.json`（且绝不触碰预埋的 `~/.seek/serve/bindings.json`）、懒建目录/空库不触盘、`Put`/`Get`/`List`/`Delete` 往返与跨实例重读、upsert 清 `session_id` 并由 `ClockFn` 推进 `updated_at`、空路径 `InvalidInput`、`Delete` 缺失返 `NotFound`、并发 `Put` 原子写无损坏/无 `.tmp`、Unix `0700`/`0600` 权限、字典序稳定列表、`yolo` 省略序列化与持久；第 10 项 `TestBindingStore_NilStoreErrors` 在 Rust 中由非空 `&self` 编译期静态消除（不适用运行时空指针检查） | `controlplane_bindings.rs`（8/9 正常/持久化/隔离用例 + 1/9 损坏矩阵共 9/9 通过），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/bindings_test.go` 损坏边界（4 项上游容错测试：`TestBindingStore_CorruptFileRebuilds`、`TestBindingStore_EmptyFileTolerated`、`TestBindingStore_MalformedEntrySkipped`、`TestBindingStore_DuplicateLastWins`）— **显式规格偏差（[m2-state-schema.md §13](../../m2-state-schema.md#13-远程控制面存储m5) / `D09`）** | T2，`crates/arbitrate-surfaces/tests/controlplane_bindings.rs` 将该 4 项映射为 Rust 严格硬报错验证（损坏 JSON / 0 字节空文件 / 裸数组或坏字段条目 / 重复 `conv_id` + 补测缺失或 `!= 1` 的 `schema_version` 与空 `project_abs_path`）：`get`/`list`/`put`/`delete` 均返回 `BindingStoreError::Corrupt` 且**绝不覆写**磁盘原始文件字节 | `controlplane_bindings.rs::corrupt_and_unsupported_schema_files_fail_loud_without_overwriting`（10 组损坏矩阵 × 4 操作全通过），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/executor_test.go` 基础执行、校验与解析（7 项：`TestExecutor_FirstTurnHappy`、`TestExecutor_ResumeRoundTrip`、`TestExecutor_YoloFlagPassed`、`TestExecutor_ValidatesRequest`、`TestExecutor_MissingBinary`、`TestExecutor_FirstTurnBootFailureNoRetry`、`TestParseSeekJSONL` 含 6 子用例） | T3，`crates/arbitrate-surfaces/src/controlplane/executor.rs`（`#[cfg(test)]` 白盒单测覆盖 `TestParseSeekJSONL` 全部 6 子用例含 `crlf tolerated`/`agent_end without session id`/跳坏行/跳 reasoning/error 无 `agent_end`/空输入，及 `LineAccumulator`/`TailBuf`/`tail_utf8`）+ `crates/arbitrate-surfaces/tests/controlplane_executor.rs`（`harness = false` + `cp_stub` 覆盖前 6 项黑盒用例：首轮无 `-resume` + 必带 `--no-cron-tick` + `cwd = req.dir`、续轮 `-resume <sid>`、`--yolo` 透传、非法请求与嵌入 `'\0'` 拒收、缺失二进制不重试且含二进制路径、首轮空输出非零退出不重试 `invocations == 1`） | `executor.rs` 单测（3/3）+ `controlplane_executor.rs`（前 6 项通过，共 24/24），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/executor_test.go` 自愈、并发与进程树清理（11 项：`TestExecutor_BadIDSelfHeals`、`TestExecutor_MidRunErrorRestartsFresh`、`TestExecutor_MidRunErrorFirstTurnRetries`、`TestExecutor_PartialExitZeroRetries`、`TestExecutor_BothAttemptsFail`、`TestExecutor_TimeoutKillsTree`、`TestExecutor_CancelKillsProcess`、`TestExecutor_CancelWhileQueuedNeverStarts`、`TestExecutor_SameConvSerializes`、`TestExecutor_CrossConvParallel`、`TestExecutor_GlobalCapQueues`） | T3，`crates/arbitrate-surfaces/tests/controlplane_executor.rs` 逐项覆盖：坏 `session_id` 自愈（`attempts=2, context_reset=true`）、中途错误自愈（有旧 session `context_reset=true`，无旧 session `context_reset=false`）、零退出无 `agent_end` 重试、二次均败透出第二次错误（优先 `err_line` 次之 `stderr` 尾 400B）、超时与取消经 TCP 哨兵验证跨平台杀灭整棵进程树（含 `--cp-stub-grandchild` 孙进程终止且归还槽位）、排队中取消永不启动子进程、同 conv 严格串行、异 conv 并发、全局并发上限队列封顶（含默认 `DEFAULT_EXEC_MAX_PARALLEL == 4`）；另补 Rust 强化用例覆盖非零退出含 `agent_end` 按成功抢救（对齐 `executor.go:408-411`） | `controlplane_executor.rs`（12 项自愈/并发/进程树/抢救用例通过，共 24/24；注：孙进程存活哨兵采用纯 `std` OS 独占文件锁 `File::lock`/`try_lock`，零网络、零 `unsafe`、原生兼容沙箱及三平台），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/executor_test.go` 流式观察与超大行（5 项：`TestRunStream_EmitSequenceLiveness`、`TestRunStream_EmitCannotMutateResult`、`TestRun_DelegatesToRunStreamNil`、`TestRunStream_SelfHealEmitsBothAttempts`、`TestRunStream_LongLineSurvives`） | T3，`crates/arbitrate-surfaces/tests/controlplane_executor.rs` 逐项覆盖：400ms 停顿实时逐行到达顺序、只读隔离（回调不可篡改 `ExecResult`）、`run` ≡ `run_stream(None)` 行为一致、自愈重跑发出两轮事件流、200 KiB+ 超大单行完整解析；另补 Rust 强化用例验证 `run_stream_with` 异步 FIFO 排空完成且跨 run `ConvGuard` 不交错 | `controlplane_executor.rs`（6 项流式与异步 FIFO 用例通过，共 24/24），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/router_test.go` 指令、过滤、去重与校验（15 项：`TestRouter_UnboundPrompt`、`TestRouter_BindThenPromptRunsInProject`、`TestRouter_BindPathValidation`、`TestRouter_RebindResetsSession`、`TestRouter_BindTildeExpands`、`TestRouter_SwitchChangesProjectAndClearsSession`、`TestRouter_NewKeepsProjectClearsSession`、`TestRouter_ProjectsRendering`、`TestRouter_CancelActiveRun`、`TestRouter_CancelNothingActive`、`TestRouter_EventIDDedup`、`TestRouter_EmptyEventIDNotDeduped`、`TestRouter_DirectAtFilter`、`TestRouter_MalformedSkipped`、`TestRouter_UnknownCommand`） | T4，`crates/arbitrate-surfaces/tests/controlplane_router.rs`（`harness = false` + `cp_stub`）逐项覆盖：未绑提示零执行、`/bind` → prompt 写回 `session_id` → 续轮 `-resume`、`/bind` 空参/不存在/普通文件报错、重复 `/bind` 重置 session 保留 `yolo`、经 `RouterConfig.home_dir` 测试 `~` 展开（全平台无跳过、零 `unsafe`）、`/switch` 未绑提示/已绑切换/坏路径不动原绑定、`/new` 保项目清 session、`/projects` 候选/`← 当前`/空配置提示、运行中 `/cancel` 发 ack + `"run 已中断"` + 不写 session、空闲 `/cancel` 提示、EventID 去重、空 `event_id` 不去重、`direct_at=false` 静默、空白文本丢弃（畸形 `ConvID` 由 `ConvID::new`/`parse` 构造期静态拦截）、未知指令回复命令表 | `controlplane_router.rs`（15 项指令/过滤/去重/校验用例 + `/cancel` 排队跨 conv 隔离通过，共 28/28），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/router_test.go` 回复管道、流式、集成与 LRU（10 项：`TestRouter_ReplyGoesToOwningFrontend`、`TestRouter_RunFailureSurfaced`、`TestRouter_BareEndKeepsStoredSession`、`TestRouter_GlobalYoloPassedThrough`、`TestRouter_PromptStreamsToStreamSender`、`TestRouter_StreamSendErrorBestEffort`、`TestRouter_ServeIntegration`、`TestRouter_StoreFailuresSurfaceAsReplies`、`TestRouter_NoFrontendForConvDropsReply`、`TestEventDedup_LRUEvictionAndTouch`） | T4 + T6，`crates/arbitrate-surfaces/src/controlplane/router.rs`（`#[cfg(test)]` 白盒单测覆盖 `TestEventDedup_LRUEvictionAndTouch` 与 `cut_command`/`abs_clean`/`resolve_project_path`）+ `crates/arbitrate-surfaces/tests/controlplane_router.rs` 逐项覆盖前 9 项：按 `ConvID` 前缀回包无串台、执行失败回复 `"run 失败：..."` 含根因、裸 `agent_end` 发 `"（本次运行没有文本输出）"` 且保留既有 `session_id`、全局 `serve.yolo` 透传 `--yolo`、`StreamSender` 前端命令不流式 + prompt 10 事件 FIFO 后跟最终 `Send` + 写回 session、`send_stream` 全错仍送达 `Reply`、`Router` 接入 `serve()` 集成闭环、绑定存储读失败（`"读取绑定失败"`）与写失败（`"写入绑定失败"`）双路径、无匹配前端静默丢弃不 panic 不串发；另补 Rust/Port 强化：`ReplySpeaker` 在 `send` 之后调用且失败不阻断文本（对齐上游 `speaker_test.go:433,465`）、`/cancel` 同时取消排队+在途任务与跨 conv 隔离、`BindingStoreError::Corrupt` 下 4 条指令与 prompt 均硬报错不覆写 | `router.rs` 单测（3/3）+ `controlplane_router.rs`（9 项上游 + 3 项强化含全链路闭环共 28/28 通过），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| `internal/controlplane/serve_test.go`（9 项：`TestServe_FanInNoCrossTalk`、`TestServe_DrainLetsInFlightHandlersFinish`、`TestServe_DrainDeadlineDropsAndCancels`、`TestServe_WedgedWriterBoundedReturn`、`TestServe_FrontendDownOthersKeepServing`、`TestServe_AllFrontendsDownStillDrains`、`TestServe_RejectsBadConfigs`、`TestServe_AlreadyCancelledCtx`、`TestExitCode_Mapping`） | T5 + T6，`crates/arbitrate-surfaces/tests/controlplane_serve.rs` 逐项覆盖全部 9 项：双前端同 native ID 背压扇入零串台、优雅排空等待在途 handler 完成返 `Ok(())` → `0`、慢 handler 超时触发取消并返 `DrainIncomplete` → `1`、卡死前端 `run()` 经 `drain_wait` 有界返回 `DrainIncomplete` → `1`、单前端崩溃其余继续服务、全前端崩溃仍排空在途并返 `FrontendsDown` → `2`、空列表/空名/重名返 `NoFrontends` → `2`、预取消 `cancel` 干净返 `Ok(())` → `0`、`exit_code` 全表（含 `Other` → `1` 与 `FrontendsDownAndDrainIncomplete` → `1`）；另补 `Arc<dyn Frontend>` 零适配接入 `serve()` 验证 | `controlplane_serve.rs`（11/11 通过），默认及 `--all-features` 全绿（macOS arm64 / rustc 1.90.0） |
| 延后与偏差登记 | ① `DEFAULT_EXEC_MAX_PARALLEL = 4` 严格对齐上游 `executor.go:34`（纠正 `m5-surfaces.md:193` 摘要笔误）；② `bindings.json` 按 [m2-state-schema.md §13](../../m2-state-schema.md#13-远程控制面存储m5) 与 `D09` 采用 `schema_version = 1` + `i64` UTC + 损坏硬报错不覆写；③ `TestBindingStore_NilStoreErrors` 由 Rust 非空 `&self` 编译期静态消除；④ `tail_utf8` 按 UTF-8 字符边界安全截断 stderr；⑤ `WebFrontend` 归 Plan 6，`VoiceFrontend` / `Speaker` / `servecli` / `arbitrate serve` 根 CLI 接线归 Plan 7 | 计划已登记 |

## 4. T7 本地验收范围与交付

- **计划位置与本地测试范围**（按 [plan-review.md §4](../../workflows/plan-review.md#执行计划的本地验收范围) 明确声明）：
  - 本计划为 **M5 中间计划**（Wave 1 并行泳道 4；全工作区阶段验收与收口归 Plan 8）。
  - **选择依据**：本计划仅在 `arbitrate-tools::bgjob` 提升 2 处既有方法可见性（零逻辑改动）并在 `arbitrate-surfaces::controlplane` 新增 5 个核心模块与配套测试，不修改根 `Cargo.toml`、`Cargo.lock`、`arbitrate-core`、`arbitrate-state`、`arbitrate-agent`、`arbitrate-tui`、`arbitrate-llm`、`arbitrate-deepseek`、`src/cli/` 或 `assets/*`。因此本地验收覆盖全部直接受影响的 crate（`arbitrate-tools`、`arbitrate-surfaces` 默认及 `--all-features`、`dependency_graph` 依赖图门禁）以及全工作区 `fmt`/`clippy`（含 `arbitrate-surfaces --all-targets --all-features` 覆盖新增 `harness = false` 集成测试）；若实施中发现跨 crate 回归或扩大改动面，立即按 `plan-review.md §4` 升级为 `cargo test --workspace --locked -- -q`。
- [x] 开发期按任务先跑受影响定向测试，最终实现基线在仓库根目录执行以下门禁命令及 `git diff --check`（避免重复安排已被大范围命令覆盖的子测试）：

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-surfaces --locked --all-targets --all-features -- -D warnings
cargo test -p arbitrate-tools --locked -- -q
cargo test -p arbitrate-surfaces --locked -- -q
cargo test -p arbitrate-surfaces --locked --all-features -- -q
cargo test --package arbitrate --locked --test dependency_graph -- -q
```

  - 说明：`cargo test -p arbitrate-surfaces --locked -- -q` 覆盖 `contracts`、既有 `rpc`/`acp`/`sessionexport` 与全部新增 `controlplane_{fake,bindings,executor,router,serve}` 集成测试及 crate 单测；`--all-features` 验证 `feishu` 特性下全部新增模块零冲突；推送后 GitHub Actions 照常执行 Linux（含 `cargo deny` 与 musl 静态构建/冒烟）、macOS、Windows 三平台原生全工作区 CI（特别实测 Windows Job Object 进程树清理与 `harness = false` 自重入替身）。
- [ ] 评审、CI 与归档交付：按 [code-review.md](../../workflows/code-review.md) 完成正式评审与独立全量复评；推送分支验证实现 SHA 的 Linux / macOS / Windows 三平台原生 CI 全绿；回写 [docs/MIGRATION.md](../../MIGRATION.md) §3.4 Plan 5 状态与 `docs/archive/m5-plan5-controlplane-core/README.md`，创建目标为 `main` 的 PR 经检查通过后按授权合并并清理本地分支。

## Review Status

- **状态**：已通过（已冻结，仅限 M5 Plan 5 执行计划）
- **计划基线**：正文第 1–376 行（含第 376 行末 LF，排除本节及前置空行），最终冻结基线 SHA-256 为 `bdf1231a5215816cd4f8a144d746252bdf5e6792069e58ddda1aa3d6b22689de`；正式评审通过起点基线（正文第 1–374 行）SHA-256 为 `ac8fbff2e1316936c30cb9ec8c7dfe502a1917348be54c1a618cc1823b9a63c0`。
- **本次阶段**：独立全量复评
- **轮次**：正式完整评审 3/3（第 1 轮由 2 名只读评审者并行检出并修正 2 项 P0 + 11 项 P1 + 8 项 P2；第 2 轮全维度复核检出并修正 1 项新引入 P1 `R2-P1-1` 及 2 项 P2；第 3 轮定向验证确认闭环）；独立全量复评 2/3（起点 `ac8fbff2...`，第 1 轮由 2 名未参与首评的独立只读评审者全量核查，审计员 1 零 P0/P1 并附 2 项 P2、审计员 2 检出 1 项 P1 `R-IND2-P1-1` 及 3 项 P2，全部修正落盘后第 2 轮全维度复核确认闭环且 0 新增 P0/P1）。
- **本地验收范围（仅执行计划）**：M5 中间计划（Wave 1 并行泳道 4），本地验证覆盖 `arbitrate-tools`、`arbitrate-surfaces`（默认及 `--all-features`）、`dependency_graph` 与全工作区 `fmt`/`clippy`（含 `arbitrate-surfaces --all-targets --all-features`），位置见 §4 T7。
- **评审基线**：[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14、[M5 阶段拆分](../../plans/m5-surfaces.md)、[M5 Plan 1](./2026-12-30-m5-plan1-foundation-contracts.md)、[DECISIONS.md](../../DECISIONS.md)（`D01`–`D21`）、[M2 Schema 规范 §13](../../m2-state-schema.md#13-远程控制面存储m5)、[dependency_graph.rs](../../../tests/dependency_graph.rs)；Rust `main @ 58cc119`；本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`。
- **功能覆盖**：§3 覆盖全部 75 项上游单测真实函数名（`frontend_test.go` 4、`bindings_test.go` 14、`executor_test.go` 23、`router_test.go` 25、`serve_test.go` 9）及 Rust/§13/`ReplySpeaker` 端口强化场景；显式登记 `DEFAULT_EXEC_MAX_PARALLEL = 4`（对齐上游源码）与 `bindings.json` §13/`D09` 硬报错偏差；`WebFrontend` 归 Plan 6，`VoiceFrontend`/`Speaker`/`servecli` 归 Plan 7。
- **完整评审覆盖及复核**：已完成（正式评审 3 轮与未参与首评的独立全量复评 2 轮均完成，全部相对路径、行号引用与锚点核实无误）。
- **已解决 P0/P1**：
  - 正式评审已解决：
    - `A-P0-1`（T3）：`Executor::attempt` 改为单任务内联并发 `drain` + `wait_leader_exit` + `terminate_and_verify_reap`（复用 `bgjob/capture.rs` 模式），消除非 `'static` `emit` 借用冲突、64 KiB 管道死锁与孤儿读任务风险。
    - `B-P0-1` + `R2-P1-1`（T5）：`serve.rs` 引入 `FrontendExitGuard` 与 `tx_guard` 严格 happens-before（先更新 `alive`/`all_frontends_down`/`stop_ingress` 再释放 `tx_guard`，以 `!fe_cancel.is_cancelled() && self.failed && remaining == 0` 精确区分崩溃与正常停机/预取消/有限前端 `Ok(())`），叠加 `Arc<CancelSource>` `CancelOnDrop` 守卫与阶段 2 `biased` 超时优先。
    - `A-P1-1`（T3）：`run_stream_with` 在 `(ConvGuard, OwnedSemaphorePermit)` 持锁范围内运行 `tokio::join!(attempt_loop, drain_fut)`，杜绝跨 run `StreamSender` 事件交错。
    - `A-P1-2` + `B-P1-1`（§3、T1–T5）：核实并替换 §3 全部 75 项上游 `func Test*` 真实锚点名，补齐 8 项遗漏行为场景。
    - `A-P1-3` + `B-P1-3`（§1、T2–T4）：全面落实 `arbitrate-surfaces`（含测试）零 `unsafe`（`SEEK_HOME` 走 `--exact` 子进程自重入、`hang_tree` 孙进程验证走纯 `std` TCP 哨兵、`~` 展开走 `RouterConfig.home_dir` 注入与纯词法 `abs_clean`、`cut_command` 修剪 `rest`）。
    - `A-P1-4`（T1）：`FakeFrontend` 在 `new()` 预建无界注入通道消除启动竞态、补 `Default` 与默认静默契约。
    - `A-P1-5`（T3）：增加启动前 `'\0'` 与 env 键校验（防 Windows `CreateProcessW` 截断）、64 KiB 尾保留 `TailBuf` 与 `Incomplete`/`Failed`/`Spawn` 诊断格式优先级。
    - `B-P1-2`（T4）：4 条指令与 prompt 路径统一区分 `NotFound` 与 `Corrupt`/`Io`，落实 `D09` 硬报错不覆写且保持跨平台写失败文案一致。
    - `B-P1-4`（T3、T5）：`serve.rs` 改用 `mpsc` 令牌零丢唤醒追踪在途 handler；`ExecutorConfig`/`ServeConfig` 补 `Default`；`ServeError::Other` 映射 `exit 1`；明确 `serve()` `where` 约束防 blanket impl 冲突。
    - `B-P1-5`（T3、T4）：`tests/cp_stub/mod.rs` 抽取共享 `run_harness` 兼容 `-q`/`--list`/`--exact` 等参数，供 `controlplane_executor` 与 `controlplane_router` 共用。
    - `B-P1-6`（§1、T2、§3）：修复全部 7 处失效相对链接与 Markdown 锚点。
  - 独立全量复评新增解决：
    - `R-IND2-P1-1`（T3、T4、§3）：将依赖内部私有类型的白盒单测 `TestParseSeekJSONL`（6 子用例 + `LineAccumulator`/`TailBuf`/`tail_utf8`）与 `TestEventDedup_LRUEvictionAndTouch`（+ `cut_command`/`abs_clean`/`resolve_project_path`）归入各自模块 `#[cfg(test)] mod tests`，外部 `tests/controlplane_{executor,router}.rs` 保持黑盒集成覆盖（22 项 + 24 项），同时同期吸纳全部 5 项 P2 强化（`ConvGuard` 字段 drop 序、`wait_leader_exit` 错码归类、`hang_tree` 超时并发 accept 余量、`std::path::absolute` + `~//` 剥离、`serve.rs` `rx_closed` 跳过阶段 2 与 `TestServe_AllFrontendsDownStillDrains` 等待自退）。
- **未解决 P0/P1**：无。
- **延后 P2**：无（正式评审及独立全量复评全部 P2 建议均已同期吸纳闭环）。
- **结论**：**已通过（已冻结）**。具备按用户授权在当前分支 `feat/m5-plan5-controlplane-core` 开工实施 M5 Plan 5 的全部前置条件。
