# M5 — 表面（rpc / acp / serve）与运维（keys / dream / benchmark）阶段拆分

> **阶段基线**　Rust `main @ a0e6649` 已包含 [M4 全部六份计划](../archive/m4/README.md)。[M4 真实调度器手测](../deferred.md#m4-收口核对)延后，未实测。本文划分 M5 的交付范围、接口、依赖和验收责任，具体执行计划分批编写与评审。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约见其 Global Constraints 1–14，本文隐含包含）· 前置参考：[m2-headless-agent.md](m2-headless-agent.md) · [m3-tui.md](m3-tui.md) · [m4-orchestration.md](m4-orchestration.md) · [DECISIONS.md](../DECISIONS.md)（`D01`–`D21`）· [CLI 源码审计](../cli-source-audit.md)。
> 源码参照：本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（`v0.12.0-5-gcb27b90`，与 [UPSTREAM-REFERENCE.txt](../../UPSTREAM-REFERENCE.txt) 一致），只读静态核对；不编译、不运行 Go 代码，不兼容旧 Go 项目文件与记录。
> §2 列出各计划交付与验收边界，§3 汇总协议契约，§7 统一维护依赖及并行顺序。具体签名和用例以执行计划核对结果为准。

---

## 1. 阶段概述

**目标**：补齐 `arbitrate` 的其余入口表面（Stdio JSON-RPC 2.0、Zed/无头编辑器 ACP 协议、浏览器与语音远程控制面 `serve`）及运维能力（`keys` 键位查询校验、`-dream`/`-dream-write` 跨项目 L 层记忆提炼审阅、`-benchmark` 自举与 FIM 评测入口），在阶段末实现**五入口全闭环（CLI / TUI / `serve` / `acp` / `-rpc`）**，并使字节原样嵌入的冻结 `assets/webfrontend.html` 对 `arbitrate serve --frontend=web` 端到端跑通。

**上游实测规模**（基于锁定 commit `cb27b90d2979f5f840526100b28ade586d034df9` 静态清点）：

| 组 | 上游包 / 文件 | 实测源码行（Go） | 实测测试行（Go） | 冻结资产 / 备注 | M5 有效范围与 Rust 落点 |
|---|---|---|---|---|---|
| RPC 组 | `internal/rpc/{registry,server}.go` + `internal/rpc/methods/{session,memory,project,hooks,stats}.go` | 1,772 | 2,274 | — | `arbitrate-surfaces::rpc`（Stdio 3 方法服务 + 资产面 `Registry` 与 12 项只读方法）+ `src/cli/rpc.rs` |
| ACP 组 | `internal/acp/{server,session,headless}.go` + `cmd/seek/main.go`（`runACP`/`acpBackend`/`acpModelMenu`） | 535（包内）+ ~260（`cmd/seek`） | 708（包内）+ 611（`cmd/seek/acp_test.go`） | — | `arbitrate-surfaces::acp` + `src/cli/acp.rs` |
| Controlplane 组 | `internal/controlplane/{frontend,router,bindings,executor,executor_unix,executor_windows,serve,speaker,voicefrontend,webfrontend*}.go` + `fake/` + `feishu/` | 4,407 | 8,152 | `webfrontend.html`（1,267 行，已冻结于 `assets/webfrontend.html`） | `arbitrate-surfaces::controlplane`（核心引擎 + Web/SSE/Auth/CSP/Gzip + Voice ASR + Speaker TTS + `feishu` 特性门控占位） |
| Serve / Keys CLI 组 | `internal/servecli/servecli.go` + `internal/keyscli/keyscli.go` | 503（343 + 160） | 1,157（1,000 + 157） | `docs/serve/*` + `deploy/seek-serve.plist` + `scripts/install-serve.sh` | `src/cli/subcommands/{serve,keys}.rs` + `arbitrate` 适配版部署样例 |
| Dream / Benchmark 组 | `internal/memory/dream.go` + `cmd/seek/{dream,benchmark}.go` | 778（316 + 154 + 308） | 562（288 + 274） | `arbitrate-state::soul` 已完成 L 层存储/合并/维护 | `arbitrate-agent::dream` + `src/cli/{dream,benchmark}.rs` |
| **M5 有效合计** | — | **~8,255**（核心包 7,995 + `cmd/seek` 胶水 ~260） | **~13,464** | 冻结 HTML 1,267 行 | 全部测试按行为规格直接用 Rust 重写，零 Go 依赖 |

**核心约束**（总纲约束 1–14 与 `D01`–`D21` 在本阶段的落点）：

1. **严格分层与零 C-sys 依赖（约束 5、8，`D02`、`D05`）**：
   - `arbitrate-surfaces` 现有内部依赖为 core、state。Plan 1 在 [既有依赖边界](../../tests/dependency_graph.rs) 内按需接入 tools、deepseek、llm、agent，保持 surfaces 与 tui 双向隔离。
   - HTTP/SSE 服务端优先复用 `Cargo.lock` 既有纯 Rust 依赖栈（`hyper`、`hyper-util`、`http`、`http-body-util`、`tokio`、`flate2`、`subtle`、`sha2`、`base64`、`getrandom`/`rand`），不引入任何破坏 Linux musl 静态二进制的 C-sys crate；注意当前 `Cargo.lock` 中 `hyper` 仅解析了 `client` 特性，Plan 1 启用 `hyper` `server+http1` 会同步向 `Cargo.lock` 引入纯 Rust 的 `httpdate`（避免启用 `hyper-util/server-auto` 拉入 `h2`），同时在 Plan 1 统一启用 `tokio` 的 `net`/`io-std` 与 `serde_json/raw_value`（仍禁止 `preserve_order`，`D03`），避免 Wave 1 并行计划争改清单；`cargo deny --workspace --locked check` 持续生效。
   - `feishu` 保留为可选渠道占位。默认构建不启用该特性、不引入外部聊天 SDK。依赖声明与实际启用的特性分别核查。
2. **冻结 `assets/webfrontend.html` 契约适配与原样保留（约束 10，`D18`）**：
   - `assets/webfrontend.html` 保持字节零改动，由 `include_str!` / `include_bytes!` 编译期嵌入（零 Node 构建链）。
   - HTTP、SSE、RPC 的客户端契约由 §3.1 统一维护。服务端使用 Rust DTO 适配冻结页面，磁盘记录仍按 Rust 自有 Schema 保存。
3. **远程控制面安全边界不简化（约束 7、8）**：
   - **绑定地址硬门控（`checkWebAddr`）**：仅允许本机 loopback（`127.0.0.1`、`127.0.0.0/8`、`::1`、`localhost`）与 Tailscale CGNAT（`100.64.0.0/10`）；明确拒绝 `0.0.0.0`、`::`、空主机、任意 LAN/公网 IP 及普通主机名，启动前置失败（`exit 2`），绝不静默回退默认地址。
   - 按 §3.1 A 保留 Host 门控、令牌鉴权、Cookie 写请求保护、CSP 与压缩边界，覆盖 Web 和挂载的语音入口。
   - Token 文件 `~/.arbitrate/serve/web.token` 以 `0600`（父目录 `0700`）原子创建，长度 ≥ 16 字符（生成 24 字节 CSPRNG → 48 hex）。
4. **ACP 无人值守安全与双锚定契约（约束 1、7，`D19`）**：
   - `arbitrate acp` 为位置入口车道（参数在 `acp` 后终止解析），通过 `SEEK_ACP_PROVIDER` / `SEEK_ACP_MODEL` / `SEEK_ACP_YOLO`（真值 `1|true|yes|on`）与 `SEEK_ACP_LOG`（仅原始协议 trace，写错不干扰协议流）控制行为；启动时不触发 TTY 向导、Windows PATH 提示或 TUI，且跳过启动自动 cron tick。
   - `session/new` 以目标 `cwd` 同时锚定权限策略与进程目录。按该项目构建或更新会话运行时，确保工具、附件、路由、项目存储及子代理均归属目标项目，避免沿用启动目录的快照。
   - `SEEK_ACP_YOLO` 仅作用于 `acp` 车道（不影响 TUI/print），开启时放开本地 `PrefYolo`，但**必须在主 `bash` 工具及子代理执行器上同步挂载与 M4 `goal`/`autopilot` 共享的 `autopilot::guard::command_guard()` 守卫**，按已有守卫范围拒绝 `git push`、修改远端、创建或合并 PR 等操作。
   - `session/set_config_option` 仅在轮次间隙允许切换模型/提供方（任意 `session/prompt` 在途时在串行分发层直接拒绝 `-32000`，消除竞态窗口）。
5. **CLI 退出码与输出流契约（约束 1，`D19`，[CLI 源码审计](../cli-source-audit.md)）**：
   - `keys` 预分发动词：无参 stderr + `exit 2`；`keys list [--json]` / `keys actions [--json]` 解析错误（含 `-h`）→ `ErrUsage` → **`exit 2`**；`keys check [file]` **无叶子帮助路径**（`-h` 被忽略并检查默认 `~/.arbitrate/keybindings.toml`），校验错误输出 stderr + **`exit 2`**（审计 J3/J15）。
   - `serve` 预分发动词：前置 help 扫描（`help` 首位、`-h`/`--help` 在 `--` 前任意位置 → stdout + `exit 0`）；无 `--frontend`、未知前端名、`--frontend=voice` 缺少 `--frontend=web`、非法 `--listen`、全部前端失败均映射 `ExitCode = 2`；排空超时丢工（`ErrDrainIncomplete`）或叠加失败映射 `ExitCode = 1`；干净排空映射 `ExitCode = 0`；`main` 绝不重复打印 `serve` 已输出的错误（审计 J13）。
   - `-dream` 默认仅预览输出到 stdout，须配合 `-dream-write` 才合并并维护 `~/.arbitrate/soul.md`（~450/500 token 上限 + 晋升/过期评估）；`-benchmark <self-hosting|fim-patch>` 强制 `PrefYolo`，任务提示词面向 Rust / Cargo 工作流（零 Go 命令），报告 JSON 输出 stdout 或 `-benchmark-out`，摘要走 stderr。
6. **Rust 原生持久化与旧数据隔离（约束 4、13，`D01`、`D05`）**：
   - 新增持久化文件统一归 `~/.arbitrate/serve/`（`Paths::serve_dir()`）并使用 Rust 自有 `schema_version = 1` + `i64` Unix 秒（UTC）：`bindings.json`（会话绑定表，原子写）、`voice-usage.jsonl`（TTS 语音调用日志），`web.token` 为纯文本密钥例外（与 `.arbitrate/project-id` 同理，不加 `schema_version`）。
   - 绝不读取 `~/.seek/serve/`、`~/.seek/keybindings.toml` 或旧 Go session/memory/subagent 数据；Web 会话浏览、记忆浏览、统计与子代理面板仅消费 Rust 创建的数据。

**阶段边界**：

- **归 M5**：
  - `arbitrate-surfaces::rpc`（Stdio `-rpc` 3 方法服务 + 资产面 `Registry` 与 5 族 12 项只读方法）
  - `arbitrate-surfaces::acp`（ACP stdio 传输、双锚定、`configOptions`、图片/文档路由桥接）
  - `arbitrate-surfaces::controlplane`（`Frontend`/`StreamSender` 端口、`BindingStore`、`Executor` 跨平台进程树、`Router`、`Serve` 三阶段排空监督、`Fake`、`WebFrontend` 全套、`VoiceFrontend` ASR、`Speaker` TTS、`feishu` 特性门控占位）
  - `arbitrate-agent::dream`（跨项目 L 层思考提炼编排，复用 `arbitrate-state::soul`）
  - 根 binary `src/cli/` 负责 `keys`、`serve`、`-rpc`、`acp`、`-dream`/`-dream-write`、`-benchmark`/`-benchmark-out`，各入口随对应计划接通。Plan 7 提供可注入的回复与调度播报适配，默认关闭。
  - 适配 `arbitrate` 的服务部署样例（`docs/serve/arbitrate-serve.{plist,service}`、`deploy/arbitrate-serve.plist`、`scripts/install-serve.sh`）与浏览器/Zed 手测清单
- **明确留 M6**：
  - Rust 全量 21+3 例 eval 评测框架与真实模型多轮基线
  - 在线前缀缓存正对照与 3×20 固定窗口实测
  - 三平台六目标正式发布流水线、真实 `RELEASE-CHANNEL.json` 身份验真与候选包升级实测
  - 活动用户文档全量重写与 `reference/upstream/` 3 个存量 Go 文件清理
- **留待 M6 之后技术债与协议演进清理**（见 [deferred.md](../deferred.md#重写后技术债与协议演进清理m6-之后)）：
  - 本阶段先按重写契约保留冻结的 `-rpc` stdio（3 方法）与 ACP v1 / 冻结前端 `POST /rpc` + SSE；后续再评估 `-rpc` stdio 退场、ACP 新能力升级及 AG-UI / A2A 扩展。

**阶段末交付物**：

1. 五入口全部可用并经 Rust 自动化验证：CLI（headless + 全部 12 预分发动词 + 3 位置车道）、TUI、`arbitrate serve`（web + voice + fake）、`arbitrate acp`、`arbitrate -rpc`。
2. 冻结 `assets/webfrontend.html` 经 Rust HTTP/SSE/RPC 集成测试逐项对齐客户端契约清单，并通过浏览器手测清单验证。
3. `-dream` / `-dream-write`、`-benchmark`、`keys` 子命令全部解除 stub 并通过 `tests/cli_contract.rs` 与专项测试。
4. 三平台（Linux/macOS/Windows）原生 CI 全绿、Linux musl 静态产物校验通过、默认构建零 `feishu` SDK 污染。

**M4 移交与可复用底座**

- **已有能力**
  - `arbitrate-core`：`ServeConfig`（`projects`/`max_concurrency`/`yolo`/`web_addr`）、`Paths::serve_dir()`、`keymap::{all_actions, check, load}`、`pricing`/`cache::Tracker`、`types::*`、`projectmd`
  - `arbitrate-deepseek`：`asr`（`ASR_MAX_BYTES = 8 MiB`、`ASR_MAX_SECONDS = 120`）、`tts`（`TTS_MAX_BODY_BYTES = 64 KiB`、`TTS_VOICE_STELLA`/`TIDE`、`wav`/`pcm`）、`Client`、`OwnedFileResolver`
  - `arbitrate-state`：`session::{Store, read_messages_page}`、`memory::ProjectMemory`、`soul::{Soul, LCandidate, merge_into_l, evaluate_pending}`、`subagents::{SubagentStore, Subagent, Follower, FollowPush, apply_event}`（已在 M4 Plan 3 专门解耦 `Manager` 供 M5 SSE 复用）
  - `arbitrate-tools`：`permission::Policy::reanchor`、`bgjob` 进程组/Windows Job 清理经验、`BashOptions.command_guard`
  - `arbitrate-agent`：`Agent::{prompt, prompt_files, set_lane}`、`SessionRuntime`、`hooksconfig::{load, TrustStore, AuditEntry}`、`friction`、`fileroute`、`distill::ChatClient`
  - `arbitrate-surfaces`：`sessionexport`
  - `src/cli/` 已有对应标志、分发入口和 [CLI 占位断言](../../tests/cli_scaffold.rs)。
- **M4 已交付的三个接口及 M5 消费方**
  1. Plan 3 复用 [`autopilot::guard::command_guard()`](../../crates/arbitrate-agent/src/autopilot/guard.rs)，在 ACP 无人值守时同时覆盖主 Bash 和子代理。
  2. Plan 5 的 Executor 向子 CLI 传递 `--no-cron-tick`，复用 [headless 启动扫描门控](../../src/cli/headless.rs)，避免远程消息额外触发调度。
  3. Plan 7 从宿主侧适配 [`SpeakerDispatcher`](../../crates/arbitrate-tools/src/routines/notify.rs) 与 [`TickOptions.speaker`](../../crates/arbitrate-tools/src/routines/tick.rs)，保持 tools 不依赖 surfaces。接口可用与默认启用分别验收。

---

## 2. 工作分解（WBS）

| 计划 | 主要交付 | 本计划完成时可验证的结果 |
| --- | --- | --- |
| 1 | 共享契约与依赖底座 | 并行计划可依据同一组接口、分发规则和协议清单开发 |
| 2 | Keys、stdio RPC、只读资产方法 | `keys` 和 `-rpc` 真实入口可用，资产方法可供 Web 注册 |
| 3 | ACP | `acp` 真实入口可用，工作目录、权限与模型切换一致 |
| 4 | Dream、Benchmark | 两个运维入口可用，隔离运行与报告契约明确 |
| 5 | 控制面核心 | 路由、绑定、执行和排空可通过替身前端独立验证 |
| 6 | Web | 冻结页面所需 HTTP、SSE、资产 RPC 可用，语音扩展接口可接入 |
| 7 | Voice、Speaker、渠道隔离、Serve | 实际 `serve` 入口、Web 与语音装配及部署样例可用 |
| 8 | 集成收口 | 确认五入口协同、占位清零、全工作区回归及阶段验收证据 |

**共享入口约定**　Plan 1 约定分发与初始化边界，保留尚未交付的占位分支。Plan 2、3、4、7 在各自交付时替换对应占位分支，同步迁移 [`tests/cli_scaffold.rs`](../../tests/cli_scaffold.rs) 中对应的占位断言，保留未交付入口的显式失败及既有帮助、列表与参数优先级保护。Plan 8 在汇合版本复验组合行为。

---

### M5.0 前置契约、冻结前端契约与底座准备（Plan 1）

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| 冻结 `webfrontend.html` 客户端契约正式归档 | 以本文 §3.1 为起点，交叉核对冻结页面和锁定版服务端的路由、鉴权、SSE 与 12 项 `/rpc` 契约，以 §3.1 为共用清单，后续发现差异时按契约变更流程同步澄清 | 逐条对照 `assets/webfrontend.html`（1,267 行）零遗漏，且 `assets/webfrontend.html` SHA-256 保持不变（`tests/assets.rs` 通过） |
| `arbitrate-surfaces` 依赖与 HTTP 栈 | 在 Plan 1 一次性启用 `arbitrate-surfaces` 所需内部依赖（`tools`/`deepseek`/`llm`/`agent`）、纯 Rust HTTP/1.1 栈（`hyper` `server+http1` 与 `hyper-util`/`http`/`http-body-util`/`subtle`，更新 `Cargo.lock` 引入 `httpdate` 且不启用 `h2`）、`tokio/{net,io-std}` 与 `serde_json/raw_value`，统一声明默认关闭的 `feishu` 特性。维持现有分层约束，另核验默认构建实际启用的特性和依赖 | HTTP 栈与 RPC/ACP 依赖一次性就绪、无新增 C-sys 依赖、Wave 1 计划无需争改 `Cargo.toml`/`Cargo.lock`。Plan 7 补齐启用特性后的扇入验证 |
| 公共类型与端口 | Plan 1 定义 `rpc` 信封、错误及 Registry 公共接口和 `controlplane` 的 Frontend、StreamSender、ConvID、Inbound、Reply、RunEvent，核实 `core::paths` 的服务路径 | Plan 2 实现 RPC 分发与方法，Plan 5 实现控制面行为和替身，两者沿用前置定义 |
| M5 Rust 自有 Schema 草案定稿 | 定义 `bindings.json`（`schema_version = 1` + `i64` UTC）、`voice-usage.jsonl`（`schema_version = 1` + `i64` UTC）与纯文本 `web.token`（`0600`）格式边界、原子写与损坏处理策略（正式开工 PR 同步回写 [m2-state-schema.md](../m2-state-schema.md)） | Schema 字段、未知版本报错与损坏降级规则无歧义 |
| 共享入口与 M4 移交 | 对照 [CLI 审计](../cli-source-audit.md)、`cmd/seek/main.go` 和 [Rust 分发](../../src/cli/mod.rs)，调整当前占位顺序以对齐上游分发优先级：`-dream` 在创建会话与 Agent 前返回，`autopilot` 位于工作树/子代理装配后，随后按 `benchmark → RPC → ACP → goal` 分流；将 `acp` 位置识别由 `args.first()` 改为 `flags.positional.first()`（兼容前置顶层 flag），并同步 `is_interactive_invocation`/`will_use_tui` 屏蔽向导与 TUI；为 `src/cli/subcommands/mod.rs` 补齐退出码与不重复打印通道（承接 `keys` `exit 2` 与 `serve` `0/1/2` 契约）。核实 §1 的三个已有接口 | 计划 2、3、4、7 各自接线时仅替换对应分支与占位断言，保持统一分发顺序与退出码契约，不再在 `src/cli/mod.rs`/`subcommands/mod.rs` 发生结构性冲突 |

---

### M5.1 批 A：`keys` 子命令 + Stdio JSON-RPC `-rpc` + 资产面 12 项只读 RPC 方法（Plan 2 · 并行泳道 1）

> Plan 1 提供公共类型，Plan 2 实现协议分发和只读方法。Plan 6 负责 HTTP 承载，Plan 7 在服务启动前装配。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/keyscli/keyscli.go` | 160 | 157 | `src/cli/subcommands/keys.rs` | `arbitrate keys <list\|check\|actions>` 子命令 | `core::{keymap, paths}` | 严格对齐 [CLI 源码审计](../cli-source-audit.md) J3/J15：① 组级无参输出帮助到 stderr 并 **`exit 2`**，`keys help`/`-h` 输出 stdout + `exit 0`；② `keys list [--json]`（默认表格，`--json` 输出 JSONL 到 stdout），解析错误含 `-h` 走 `ErrUsage` → **`exit 2`**；③ `keys actions [--json]`（`--json` 输出 JSON 数组到 stdout），同 `ErrUsage` → **`exit 2`**；④ `keys check [path]` **无叶子帮助分支**（非 `-` 开头首个参数作路径，否则默认 `~/.arbitrate/keybindings.toml`，`-h` 等被忽略并执行真实校验），发现错误输出 stderr 并返回 `ErrUsage` → **`exit 2`** |
| `internal/rpc/registry.go` | 155 | 189 | `arbitrate-surfaces::rpc::registry` | 传输无关 JSON-RPC 2.0 `Registry`、信封与错误码模型 | `serde`, `serde_json` | 标准码 `-32700`（ParseError）、`-32600`（InvalidRequest）、`-32601`（MethodNotFound）、`-32602`（InvalidParams）、`-32603`（InternalError）；冻结应用码 `-32001`（SessionNotFound）、`-32002`（MemoryNotFound）、`-32003`（ProjectNotFound）、`-32004`（PermissionDenied 预留）、`-32005`（RateLimited）；`id` 保留 `RawValue` 原样回显（string/number/null），无 `id` 视为 notification；启动期注册、运行期只读并发分发 |
| `internal/rpc/server.go` | 371 | 257 | `arbitrate-surfaces::rpc::stdio` + `src/cli/rpc.rs` | `arbitrate -rpc` Stdio JSON-RPC 2.0 驱动服务 | `agent`, `state::session`, `core::{cache, pricing}` | **冻结 3 方法集合（独立于资产面 Registry）**。`agent/info` 返回 `{version:"0.9.0",model,yolo,session_id?}`。`agent/prompt` 通过 `agent/event` 发送 `turn_start`、`text_delta`、`reasoning_delta`、`tool_start`、`tool_delta`、`tool_end` 和 `turn_end`。Agent 失败仅回一次 `-32603`。首个成功轮次才发布新会话，截断轮保留上下文且不计费。`session/list` 对当前会话显示最近成功提交所属请求的轮次和工具数，账本保留累计值。`-no-save` 仍可列已保存会话，info 和 prompt 结果省略会话 ID。按行串行读写 NDJSON，缓冲上限 4 MiB，每帧立即刷新，监听提示仅写 stderr |
| `internal/rpc/methods/session.go` | 347 | 520 | `arbitrate-surfaces::rpc::methods::session` | 资产面会话只读方法（3 项） | `state::session`, `core::types` | 注册 `session/list`（返回 `{sessions: [{sid, title, last_at, turns, model, ...}]}`，空列表输出 `[]`，标题取首条 user 消息单行截断，时间按 RFC3339 格式化供冻结前端 `new Date(...)` 解析）、`session/get`（校验 `sid` 非空且合法，缺失返 `-32001`，返回 `{header, turns, cumulative_usage, ...}`）、`session/messages`（复用 `Store::read_messages_page`，默认页大小 50、上限约束，返回 `{messages, next_cursor}`，将 Rust 磁盘扁平 `DiskToolCall` 投影为前端 `appendMsg` 所需 `{role, content, tool_calls?: [{function: {name, arguments}}], tool_call_id?}` 嵌套形状） |
| `internal/rpc/methods/memory.go` | 251 | 371 | `arbitrate-surfaces::rpc::methods::memory` | 资产面记忆只读方法（3 项） | `state::memory`, `core::paths` | 注册 `memory/projects`（扫描 `~/.arbitrate/projects/` 按 `last_active_at` 新→旧排序返回 `{projects: [{project_id, memories, last_active_at, ...}]}`，零写盘副作用）、`memory/list`（校验 16-hex `project_id`，缺失项目返 `-32003`，返回 `{memories: [{name, tagline, pinned, stale, updated_at, ...}]}`）、`memory/get`（缺失条目返 `-32002`，返回 `{name, tagline, content, tags, created_at, updated_at, recall_count, pinned, stale, auto_sourced}`）；时间戳输出 RFC3339 |
| `internal/rpc/methods/project.go` | 186 | 178 | `arbitrate-surfaces::rpc::methods::project` | 资产面项目只读方法（2 项） | `state::{memory, session}`, `core::{paths, projectmd}` | 注册 `project/list`（聚合项目记忆、会话计数与路径信息）、`project/get`（按 `project_id` 返回项目详情与可用的项目指引、钩子配置路径，缺失返 `-32003`） |
| `internal/rpc/methods/hooks.go` | 278 | 381 | `arbitrate-surfaces::rpc::methods::hooks` | 资产面钩子与审计只读方法（2 项） | `agent::hooksconfig`, `state::session`, `core::paths` | 注册 `hooks/list`（只读展示合并后的配置，不触发信任交互、Shell 检查或执行，不改变实际运行钩子的信任门禁）、`hooks/audit/tail`（按 `from_ts`/`project_id`/`limit` 查询审计记录，拒绝 `follow=true`，只读不触发信任弹窗） |
| `internal/rpc/methods/stats.go` | 184 | 378 | `arbitrate-surfaces::rpc::methods::stats` | 资产面缓存/成本与摩擦只读方法（2 项） | `state::session`, `agent::friction`, `core::{pricing, types}` | 注册 `stats/cache`（空 `sid` 回退最新会话，缺失返 `-32001`，返回 `{sid, model, usage, hit_ratio, cost_usd}`，服务端按查询时费率估算 `cost_usd`，保留 D04 历史账本）、`stats/friction`（基于 `arbitrate-agent::friction` 折叠返回会话摩擦指标） |

**批 A 独立验收判据**：
- `tests/cli_keys.rs` 与 `tests/cli_contract.rs` 覆盖 `keys` 组及 `list`/`actions`/`check` 全部退出码（含 `exit 2` 与 `keys check -h` 特例）。
- `arbitrate-surfaces::rpc` 单元测试覆盖全部 12 项资产面方法（正常、参数无效 `-32602`、资源缺失 `-32001/-32002/-32003`、未知方法 `-32601`、非法 JSON `-32700`、通知无回包、RFC3339 时间与前端字段形状）。
- `tests/cli_rpc.rs` 驱动真实 `arbitrate -rpc` 进程经 mock HTTP provider 完成 `agent/info` → `agent/prompt`（断言 `agent/event` 通知流与会话落盘）→ `session/list` 端到端闭环。

**冷启动时限（2026-12-31，经用户确认）**

本机 macOS 新构建的 CLI 和 MCP 替身首次运行实测约 28–29 秒。所有使用 `DiscoveryOptions::default()` 的入口为每个 MCP 服务分配 45 秒（原 15 秒），连接、初始化和工具枚举共用这个期限。服务按顺序发现，每个无响应的服务最多增加 30 秒等待。显式期限和主动取消仍然生效，后续工具调用默认 60 秒。

进程测试为首次 RPC 回复和包含进程启动的一次性用例预留 60 秒。已就绪后的独立请求、取消和退出仍按 15 秒验证。MCP 客户端直接握手测试使用产品默认发现期限，卡死、强制终止、回收和纯内存协议测试仍使用各自原有时限。详见 [Plan 2 实施记录](../superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md#冷启动时限调整2026-12-31)。

---

### M5.2 批 B：ACP 协议栈与 `arbitrate acp` 入口（Plan 3 · 并行泳道 2）

> 按锁定版单进程单会话模型协调工作目录、活动轮次与取消记录，防止在途工具切换到另一项目。核对 [SessionBuilder](../../crates/arbitrate-agent/src/session.rs) 的父子装配，确保共享守卫覆盖两条执行路径，仅设置 `parent_command_guard` 无法覆盖子代理。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/acp/headless.go` | 71 | 134 | `arbitrate-surfaces::acp::headless` | ACP 无头环境变量解析 | `std` | 解析 `SEEK_ACP_YOLO`（仅 `1\|true\|yes\|on`，忽略大小写与空白）、`SEEK_ACP_PROVIDER`、`SEEK_ACP_MODEL`（trim 后空串视为未设置）；可注入 `getenv` 闭包便于单测；严格限定仅在 `acp` 车道生效，绝不污染 TUI/print |
| `internal/acp/session.go` | 80 | 208 | `arbitrate-surfaces::acp::session` | `AnchorSession` 工作目录双锚定 | `core::paths` | 定义解耦 `Reanchorer` trait（`Policy::reanchor` 满足）；`anchor_session(cwd, reanchorer)` 对非空 `cwd` 校验目录存在与规范化，**同时执行 `reanchorer.reanchor(abs)` 与 `std::env::set_current_dir(&abs)`**；空 `cwd` 保持当前进程目录（Zed 兼容无副作用）；返回 `Anchor { abs, name (basename), project_id (16-hex) }` |
| `internal/acp/server.go` | 384 | 366 | `arbitrate-surfaces::acp::server` | ACP JSON-RPC 2.0 over newline-delimited stdio 传输与调度 | `tokio`, `serde_json` | 实现 `Backend` trait（`initialize` / `new_session` / `prompt` / `set_config_option`）与 `Server::serve` 串行读循环；支持 5 个方法：`initialize`（回传 `protocolVersion` 与 `agentCapabilities { loadSession: false, promptCapabilities: { image: true } }`）、`session/new`（返回 `sessionId` + `configOptions`）、`session/prompt`（**在串行分发层同步解析参数并登记 cancel token，再 spawn 异步任务执行，保证与 `set_config_option` 零竞态**，通过 `session/update` notification 推送增量，取消返 `stopReason: "cancelled"`）、`session/set_config_option`（任一 prompt 在途立即拒 `-32000`；仅接受 `select` 字符串值，拒绝布尔载荷 `-32602`）、`session/cancel`（触发对应会话 cancel）；未知请求返 `-32601`，未知通知静默忽略；写端加锁保帧完整 |
| `cmd/seek/main.go`（`acpLane`/`runACP`/`acpBackend`/`acpModelMenu`）+ `cmd/seek/acp_test.go` | ~260 | 611 | `src/cli/acp.rs` + `src/cli/mod.rs` | `arbitrate acp` 车道装配、模型下拉菜单、多模态与远端写守卫 | `surfaces::acp`, `agent`, `tools::permission`, `cli::{provider, vision}` | ① 位置车道识别（`acp` 位于首个位置参数，`flag.Parse` 在此终止，屏蔽 TTY 向导/PATH 提示/TUI/自动 cron tick）；② 凭据与模型优先级 `flag > SEEK_ACP_PROVIDER/MODEL > auto`；③ 权限与守卫：默认 `PrefDeny`，`SEEK_ACP_YOLO=1` 升为 `PrefYolo` 且在主 `bash` 工具与子代理执行器同时挂载 `autopilot::guard::command_guard()` 守卫（阻断 `git push`/远端修改/`gh pr\|repo\|release\|api`）；④ `acpModelMenu` 基于当前车道与 `opencatalog` 行生成 `configId="model"` 下拉选项（值格式 `<provider>:<model>`），`set_config_option` 仅接受已宣告选项并调用 `Agent::set_lane`；⑤ `Prompt` 事件映射为 ACP `session/update`（`agent_message_chunk`、`agent_thought_chunk`、`tool_call`、`tool_call_update`），图片 `ContentBlock`（`image/png\|jpeg\|webp\|gif` base64）走 `vision` 路由，文本中的文件引用走 `fileroute`；⑥ `SEEK_ACP_LOG=<path>` 开启 `<< `/`>> ` 原始协议 trace（写失败吞错不扰流） |

**批 B 独立验收判据**：
- `arbitrate-surfaces::acp` 单元测试覆盖 5 个 ACP 方法、在途 `prompt` 拦截 `set_config_option`、`session/cancel` 中断、布尔 `set_config_option` 拒 `-32602`、未知方法 `-32601`、双锚定成功/非法目录报错、`SEEK_ACP_*` 环境变量真值表。
- ACP 入口在非启动目录用替身服务验证会话锚定、文件与项目状态归属、多模态、换模和取消。`SEEK_ACP_YOLO=1` 时核实主工具和子代理两条路径，本地操作与远端写守卫均生效，日志不污染协议流。

---

### M5.3 批 C：运维双入口 `-dream` / `-dream-write` 与 `-benchmark`（Plan 4 · 并行泳道 3）

> 复用 Plan 1 的分发规则。运维实现不依赖 surfaces，根 CLI 分发与其他入口共享。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/memory/dream.go` | 316 | 288 | `arbitrate-agent::dream` | 从项目与会话提炼 L 层候选 | `state::{memory, soul}`, `agent::distill::ChatClient` | Agent 负责思考模式推理、输入构造、结果解析和证据过滤。按 `FilterByEvidence` 对来源去空白、忽略大小写并去重，保留至少两个不同非空来源的候选（项目或 `session:` 引用）。复用 state 的格式化与存储能力，保持 state 无网络依赖。 |
| `cmd/seek/dream.go` | 154 | —（补 Rust 集成测试） | `src/cli/dream.rs` + `src/cli/mod.rs` | `-dream` / `-dream-write` CLI 入口与审阅写入闭环 | `agent::dream`, `state::{memory, session, soul}` | ① 需要 DeepSeek 思考客户端（非 DeepSeek 车道清晰报错退出）；② 扫描 `~/.arbitrate/projects/` 全部非空项目活跃记忆（全空或无项目提示 stderr 正常返回 0）+ best-effort 收集最近最多 30 个会话 × 每会话末尾 10 条消息（单会话失败静默跳过）；③ 3 分钟单次思考超时；④ **默认 `-dream` 仅预览**（打印 Markdown 候选列表 + 提示 `-dream-write`），不修改 `~/.arbitrate/soul.md`；⑤ `-dream-write` 加载 `Soul` → `merge_into_l`（Jaccard ≥ 0.55 / CJK 相似度去重）→ `evaluate_pending`（来源 ≥ 3 且满 14 天晋升 Stable，超 30 天过期清理）→ `apply_maintenance` 原子写盘并遵守 ~450/500 token 预算；⑥ `-dream-write` 单独传入且未设 `-dream` 的边界行为与提示明确测试 |
| `cmd/seek/benchmark.go` | 308 | 274 | `src/cli/benchmark.rs` + `src/cli/mod.rs` | `-benchmark` 与 `-benchmark-out` | `agent`, `state::session`, `core::{cache, pricing}` | 保留 `self-hosting` 与 `fim-patch` 的目标、`PrefYolo`、逐轮保存和指标判定。任务提示词改为 Rust/Cargo。`thresholds_met` 仅判断缓存命中率至少 0.60 及 FIM 调用数分别至少 0 和 1，最终通过还要求无运行错误。未知任务报错，未达标先输出完整报告再返回非零。隔离与 M6 交接见 §3.2。 |

**批 C 独立验收判据**：
- `arbitrate-agent::dream` 单元测试覆盖 多来源筛选与去重、围栏 JSON 解析、空结果、Markdown 格式化与 `Soul` 合并晋升往返。
- `tests/cli_dream.rs` 用 mock DeepSeek provider 验证 `-dream` 预览零写盘、`-dream-write` 写入 Pending + 晋升 Stable + 重启重读、无项目/空项目优雅退出。
- `tests/cli_benchmark.rs` 用 mock provider 验证 `self-hosting`（达标 pass 与缓存不足 fail）、`fim-patch`（FIM 调用 0 次 fail 与 ≥1 次 pass）、turn 6+ 增量命中率计算、`-benchmark-out` 写文件与未知任务名报错。 隔离环境中验证成功、失败或取消均不覆盖调用方已有改动。

---

### M5.4 批 D：远程控制面 `controlplane`（Plan 5 + Plan 6）

> **拆分为 Plan 5（Wave 1 并行泳道 4：核心控制面引擎）与 Plan 6（Wave 2 并行泳道 5：WebFrontend 全套实现）**，降低单 PR 体量并允许核心引擎与 RPC/ACP/Dream 并行推进。

#### D1. Controlplane 核心引擎（Plan 5 · Wave 1 并行泳道 4）

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/controlplane/frontend.go` + `fake/fake.go` | 206 | 167 | `arbitrate-surfaces::controlplane::{frontend, fake}` | `Frontend` / `StreamSender` 端口、`ConvID`、测试用 `FakeFrontend` | `std`, `tokio` | `ConvID`（`<frontend>:<native>`，按首个 `:` 拆分，native 可含 `:`，缺任一侧无效）；`Inbound { conv, text, sender, event_id, direct_at }`；`Reply { text }`；`RunEvent`（映射子进程 NDJSON 行）；`Frontend`（`name`/`run`/`send`）与可选 `StreamSender`（`send_stream`）解耦；`FakeFrontend` 供 `--frontend=fake` 与全链路测试 |
| `internal/controlplane/bindings.go` | 260 | 419 | `arbitrate-surfaces::controlplane::bindings` | 会话→项目绑定持久化存储 | `core::paths`, `state::atomic` | 存储路径 `~/.arbitrate/serve/bindings.json`（测试可注入路径）；**Rust 自有 `schema_version = 1` + `i64` UTC**；进程内互斥锁 + 原子写（`tmp + sync + rename`，0600/0700）；支持 `get`/`list`/`put`/`delete`；缺失文件视为空表，未知 `schema_version` 或损坏 JSON 显式报错（`D09`），不静默覆写丢绑定 |
| `internal/controlplane/executor.go` + `executor_{unix,windows}.go` | 631 | 1,159 | `arbitrate-surfaces::controlplane::executor` | `arbitrate` 子进程调度器、流式解析、单次自愈与跨平台进程树清理 | `tokio::process`, `serde_json` | 调用 `<arbitrate_bin> -p <msg> --json --no-cron-tick [-resume <sid>] [--yolo]`（`stdin = null`，`cwd = req.dir`，无 shell）；① 双层并发控制：每 `ConvID` 串行门控（支持 cancel 等待）+ 全局信号量（默认 `max_parallel = 4`，由正值 `serve.max_concurrency` 覆盖）；② 逐行流式读取 stdout NDJSON 折叠 `seekOutcome` 并实时回调 `emit(RunEvent)`；③ **单次自愈重试**：按上游 `retryable` 判定，仅可重试的失败以新会话重跑一次，只有放弃原会话时才标记 `context_reset`，二进制缺失/非法目录等确定性失败不重试；④ 超时/取消（`/cancel`）时按平台杀整棵进程树（Unix 独立进程组 `killpg(SIGKILL)`；Windows Job Object 终止，复用 M2 `bgjob` 经验），回收子进程后归还槽位 |
| `internal/controlplane/router.go` | 522 | 828 | `arbitrate-surfaces::controlplane::router` | 消息过滤、指令与执行调度 | `controlplane::{frontend, bindings, executor}` | 按事件 ID 去重、过滤未指向机器人的消息并校验输入。处理 `/bind`、`/projects`、`/switch`、`/new`、`/cancel`，区分首次绑定和已有绑定的切换，保留绑定级权限。普通请求按绑定执行，沿用 `serve.yolo` 与绑定设置的组合语义，回写会话并向来源前端回传事件和回复。为 Plan 7 留可选播报端口，文本先发，语音失败不影响文本。 |
| `internal/controlplane/serve.go` | 305 | 464 | `arbitrate-surfaces::controlplane::serve` | 多前端扇入、三阶段优雅排空与 `ExitCode` 0/1/2 契约 | `tokio` | 校验前端列表非空且 `name()` 无重复（冲突拒绝防串台）；并发启动全部前端扇入统一队列；收到 `ctx` 取消或全部前端异常退出后执行**三阶段停机**：① 取消前端入站；② `drain`（默认 `DrainWait = 10s`）继续派发队列残余直至全部 `run` 退出或超时（超时置 `ErrDrainIncomplete`）；③ `settle`（`HandlerGrace = 5s`）等待在途 handler 收尾，超时取消 handler `ctx` 再给一次 `HandlerGrace`；**退出码单一权威 `exit_code(err)`**：`Ok` → `0`，含 `ErrDrainIncomplete`（含与 `ErrFrontendsDown` 叠加）→ `1`，`ErrNoFrontends` / `ErrFrontendsDown` / 配置错误 → `2` |

**批 D1（Plan 5）独立验收判据**：
- `controlplane` 核心单元测试覆盖：`ConvID` 编解码与坏值、`BindingStore` 原子写/重启读取/损坏报错、`Executor` 同 conv 串行 + 跨 conv 并发上限 + 可重试失败的单次自愈与会话重置 + `/cancel` 与超时跨平台进程树清理、`Router` 5 条指令 + LRU 去重 + 未绑定提示 + 会话 ID 回写及可选播报顺序、`Serve` 三阶段排空与 `ExitCode` 0/1/2 全组合（含 `ErrDrainIncomplete + ErrFrontendsDown` 归 1）。

---

#### D2. `WebFrontend` 全量实现（Plan 6 · Wave 2 并行泳道 5）

> 依赖 Plan 2 的只读方法和 Plan 5 的控制面。Plan 6 提供启动前挂载 `/voice` 的接口及按 Web 会话独立推送语音事件与回复的能力。Plan 7 负责接入语音处理器和实际服务装配。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/controlplane/webfrontend.go` + `webfrontend_conv.go` | 680 | 1,078 | `arbitrate-surfaces::controlplane::web` | HTTP 路由、监听地址、令牌与会话 | `hyper`, `state::atomic`, `core::paths` | 依照 §1 和 §3.1 A–B 装配根页面、状态与消息入口，支持语音预挂载。使用默认地址 `127.0.0.1:8790`，启动横幅含访问地址与首次换票链接。 |
| `internal/controlplane/webfrontend_auth.go` | 172 | 284 | `arbitrate-surfaces::controlplane::web_auth` | 统一鉴权与写请求保护 | `subtle`, `http` | 按 §3.1 A 将 Host 门控置于所有路由最外层，复用令牌校验与写请求保护。 |
| `internal/controlplane/webfrontend_static.go` | 194 | 235 | `arbitrate-surfaces::controlplane::web_static` | 启动期 CSP hash 钉死与运行时 gzip 中间件 | `sha2`, `base64`, `flate2` | 启动时从嵌入的 `assets/webfrontend.html` 提取内联 `<script>` 与 `<style>` 计算 SHA-256 hash 构造 `Content-Security-Policy` 响应头（封堵注入脚本与 `eval`）；`with_gzip` 按 `Accept-Encoding: gzip` 压缩 HTML/JSON 等文本响应，**显式旁路 `/events`（`text/event-stream`）保证 SSE 零缓冲** |
| `internal/controlplane/webfrontend_stream.go` | 210 | 553 | `arbitrate-surfaces::controlplane::web_stream` | `StreamSender` 实现、SSE 帧扇出与服务端实时计费 | `core::pricing`, `controlplane::web` | 实现 `StreamSender::send_stream`：为每 conv 维护活跃 `webRun{id, model, session_id}`；将子进程 `RunEvent` 折叠并扇出到该 conv 的全部 SSE 订阅者（16 帧缓冲满则丢弃、不阻塞 executor）：`text_delta`（跳过 reasoning）→ `event: delta` `{run, text}`；`tool_start`/`tool_end` → `event: tool` `{run, id, name, phase, ok?}`（不下发 args/result）；`turn_end` → `event: usage` `{run, prompt, completion, cache_hit, cost_usd}`（服务端调用 `core::pricing` 计价）；`Send` 弹出活跃 `webRun` 并发送默认事件 `{conv, text, run?, session_id?}`；SSE 头 `Content-Type: text/event-stream` / `Cache-Control: no-cache` / `X-Accel-Buffering: no`，首帧 `retry: 3000\n\n`，15s `: ping\n\n` 心跳 |
| `internal/controlplane/webfrontend_rpc.go` | 93 | 449 | `arbitrate-surfaces::controlplane::web_rpc` | `POST /rpc` 资产面端点托管 | `surfaces::rpc` | 需通过 `auth`；仅允许 `POST`（否则 405）；请求体上限 `1 MiB`（超限 413）；单调用模式（数组批量返 HTTP 200 + JSON-RPC `-32600`）；解析/信封/分发错误一律 HTTP 200 返回 JSON-RPC 错误信封，通知返 `204 No Content`；`NewWeb` 初始空 `Registry`（全部返 `-32601`），由 `servecli` 装配阶段挂载 5 族 12 项只读方法 |
| `internal/controlplane/webfrontend_subagents.go` + `webfrontend_topic.go` | 293 | 852 | `arbitrate-surfaces::controlplane::{web_subagents, web_topic}` | `GET /subagents` 列表/详情与 `/events?topic=subagents` 增量推送 | `state::subagents`（M4 Plan 3 已交付） | ① `GET /subagents`（需 `auth` + 已绑定 conv，未绑定返 400）：列表模式 `?parent=<sid>` 调用 `SubagentStore::list_project` 返回折叠数组；详情模式 `?sub=<sub-sid>`（优先于 `parent`）返回 `{sub, last_assistant}`（缺失返 404）；② `/events?conv=...&topic=subagents`：校验 topic 仅允许 `"subagents"` 且 conv 已绑定（非法或未绑定在写 SSE 头前返 400 JSON）；按 `index_path` 共享单一 `subagents::Follower` 轮询任务（订阅数即引用计数，末订阅断开自动退出，结构性杜绝跨项目串推）；客户端 topic 通道容量 256 采用 **drop-oldest** 淘汰策略，推送 `event: subagents` `{topic, event, sub}` |

**批 D2（Plan 6）独立验收判据**：
- 按 §3.1 验证 Web 自有契约。测试中注入 Plan 2 方法集，使用替身核对语音路由挂载、鉴权与 SSE 隔离。含 ASR 的完整语音链路归 Plan 7。
  - 地址绑定：`127.0.0.1:0`/`[::1]:0`/`100.64.x.y` 通过检验，`0.0.0.0:8790`/`[::]:8790`/`192.168.1.10:8790`/`example.com:8790` 被拒；
  - 核对 §3.1 A 的凭据优先级、首次换票、Cookie 写请求保护、Host 门控、CSP 和 SSE 不压缩。
  - 聊天与流式：两 conv 间 SSE 严格隔离、`/bind`/`/projects`/`/switch`/`/new`/`/cancel` 经 `POST /msg` 透传、`delta`/`tool`/`usage` 与带 `run`/`session_id` 的最终 `reply` 顺序与字段匹配前端 `assets/webfrontend.html`；
  - 资产面与任务面板：`POST /rpc` 全 12 项方法与错误码、`GET /subagents` 列表/`?sub=` 详情、`/events?topic=subagents` 先订阅后写入 `subagents.jsonl` 实时收到推送且跨项目零泄漏、满缓冲 drop-oldest。

---

### M5.5 批 E：语音前端 `VoiceFrontend` + `Speaker` TTS + `feishu` 特性门控 + `servecli` 装配（Plan 7 · Wave 2 并行泳道 6）

> **并行属性**：本计划内 `Speaker`（TTS）与 `feishu` 特性门控模块**不依赖 Plan 6，可与 Plan 6 并行开发**；`VoiceFrontend::attach(web)` 与 `servecli` 装配在 Plan 6 合入后完成接线。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/controlplane/voicefrontend.go` | 352 | 513 | `arbitrate-surfaces::controlplane::voice` | 按住说话入站语音前端（`--frontend=voice`） | `deepseek::asr`, `controlplane::web` | 定义 `VoiceAsr` trait + `DeepSeekVoiceAsr` 实现（复用 M1 `arbitrate-deepseek::asr`）；无独立监听端口，须通过 `attach(&mut WebFrontend)` 在 `run` 前挂载 `POST /voice`（受同款 `auth` + `write_gate` 保护）；校验体大小 ≤ `8 MiB`（超限返 413）、魔数嗅探合法音频（PCM16 WAV 或 Ogg Opus）、读取 `X-Seek-Conversation`（回显目标 web conv）、`X-Seek-Device`（构造独立绑定会话 `voice:<device>`，上限 1024 设备追踪防内存膨胀）与 `X-Seek-Voice-Event`（作 `Inbound.event_id` 去重）；队列深度 4 异步调用 ASR，成功在 web conv SSE 推 `event: voice` `{text}` 并向 router 投递 `Inbound`，失败推 `event: voice-error` `{error}`；`send` 将语音回复独立推送回对应页面，不结束同一页面在途的文字流 |
| `internal/controlplane/speaker.go` | 386 | 481 | `arbitrate-surfaces::controlplane::speaker` | 出站 TTS、限流与播放 | `deepseek::tts`, `core::paths` | 实现按会话限流、可注入的合成与播放、用量记录。播放成功删除临时 WAV，无播放器或播放失败则保留音频文件。宿主适配 Router 回复及 M4 调度通知，默认关闭，语音输入不自动启用播报。 |
| `internal/controlplane/feishu/{doc,frontend}.go` + `buildtags_test.go` | 103 | 179 | `arbitrate-surfaces::controlplane::feishu`（`#[cfg(feature = "feishu")]`） | 外部聊天渠道特性隔离占位与构建门禁 | `controlplane::frontend` | 镜像上游 D-F1：`feishu` 占位前端仅在启用 `--features feishu` 时参与构建和替身扇入验证，不新增生产 `serve` 前端选项，默认构建零飞书/外部 IM SDK 依赖；测试同时覆盖默认构建排除验证（`tests/dependency_graph.rs`）与 `--features feishu` 扇入验证 |
| `internal/servecli/servecli.go` + `docs/serve/*` + `deploy/seek-serve.plist` + `scripts/install-serve.sh` | 343 | 1,000 | `src/cli/subcommands/serve.rs` + `deploy/arbitrate-serve.plist` + `docs/serve/` + `scripts/install-serve.sh` | `arbitrate serve` 子命令装配、信号排空与服务部署样例 | `surfaces::controlplane`, `surfaces::rpc`, `core::config` | 严格对齐 [CLI 源码审计](../cli-source-audit.md) J13：① 前置 help 扫描（`help` 首位、`-h`/`--help` 在 `--` 前任意位置 → stdout + `exit 0`）；② 支持可重复 `--frontend`（注册 `fake`/`web`/`voice`）与 `--listen`（覆盖 `serve.web_addr`，不修改原 `Config`）；③ 空 `--frontend`、未知前端、`--frontend=voice` 缺 `--frontend=web`、非法 `--listen` 均打 stderr 并包装 `ErrNoFrontends` 走 `exit 2`；④ 为 `web` 挂载 5 族 12 项只读 RPC 方法、为 `voice` 调用 `attach(web)`；⑤ 监听 `SIGINT`/`SIGTERM` 触发三阶段优雅排空，按 `controlplane::exit_code` 返回 `0`/`1`/`2` 且 `main` 不重复打印错误；⑥ 适配 `deploy/arbitrate-serve.plist`、`docs/serve/arbitrate-serve.{plist,service}`、`scripts/install-serve.sh`（默认 `~/.local/bin/arbitrate`、强杀超时 30s > `10s + 2×5s`） |

**批 E（Plan 7）独立验收判据**：
- `VoiceFrontend` 测试覆盖：`POST /voice` 正常转写回显 `voice` 事件 + 路由至 `voice:<device>`、超 8 MiB 返 413、非法容器在入队前拒绝，入队后 ASR 失败推 `voice-error`、重复 `X-Seek-Voice-Event` 去重、Cookie 写面 CSRF 校验。
- `Speaker` 覆盖按会话限流、播放成功清理和失败降级留存、用量记录、Router 文本优先及调度通知适配。
- `tests/cli_serve.rs` 覆盖 `serve` 无参 exit 2、`--frontend=voice` 缺 `web` exit 2、非法 `--listen 0.0.0.0:8790` exit 2、`--frontend=web -h` stdout/0、真实 web+fake 烟测（`GET /` 200 HTML → 无 token `POST /msg` 401 → 鉴权 `POST /msg` → SSE 收 `unboundHint` → 信号排空退出 0）。
- 默认构建排除 `feishu`，显式启用后验证替身扇入。服务装配保持锁定版的生产前端集合。

---

### M5.6 阶段验收（Plan 8 · Wave 3 串行收口）

- [ ] **入口与分发**。确认各计划已替换 `keys`、`serve`、`-rpc`、`acp`、`-dream`、`-benchmark` 的占位逻辑。核对 [CLI 契约](../cli-source-audit.md) 中的组合优先级、初始化顺序、帮助、退出码和输出流，保留既有入口回归。
- [ ] **五入口闭环验证**：以 Rust mock provider 与自有 Rust 创建的数据端到端验证 CLI（headless）、TUI、`arbitrate serve --frontend=web --frontend=voice`、`arbitrate acp`、`arbitrate -rpc` 五入口驱动同一 Agent/Session/Memory/Subagent 体系；确认零 `~/.seek`/`.seek` 回退读取（预置诱饵目录不被读取或修改）。
- [ ] **冻结 `assets/webfrontend.html` 契约零回归**：`tests/assets.rs` 校验冻结 HTML/LICENSE/NOTICE 字节零变化；Rust HTTP/SSE/RPC 集成测试逐条通过 §3.1 全部端点、安全头、Cookie/CSRF、SSE 事件、`POST /rpc` 12 方法与 `/subagents` 任务面板断言。
- [ ] **ACP 无人值守边界**。核对会话锚定、主工具和子代理守卫、轮间换模及协议输出隔离。
- [ ] **Dream & Benchmark 离线验收**：`tests/cli_dream.rs` 验证 `-dream` 预览只读与 `-dream-write` N≥2 过滤/合并/晋升/token 预算；`tests/cli_benchmark.rs` 验证 Rust/Cargo 预设任务指标计算、阈值判定与 JSON 报告输出。
- [ ] **依赖与平台**。核对默认和全特性依赖图、surfaces 与 tui 双向隔离、默认构建未启用 `feishu`，以及 Linux 依赖审计和 musl 静态产物。三平台原生 CI 通过，并按 [AGENTS.md](../../AGENTS.md#ci-触发与-rust-缓存) 核对收口实现 SHA 的无缓存运行。
- [ ] **必需手工验收清单（单列登记，不混入自动化宣称）**：
  - 浏览器手测 `arbitrate serve --frontend=web --frontend=voice`（含 `/?token=` 换票跳 `/`、聊天流式与工具折叠、快捷指令 `/bind`/`/projects`/`/switch`/`/new`/`/cancel`、会话分页浏览器、记忆浏览器、统计视图、后台子代理实时面板、localhost 麦克风按住说话 `--frontend=voice`）；
  - Zed（或兼容 ACP 客户端）连接 `arbitrate acp` 手测握手、多轮对话、图片粘贴、模型切换与取消。

---

## 3. 接口契约（冻结前端契约清单 + 跨 Crate 暴露面）

### 3.1 冻结 `assets/webfrontend.html` 客户端契约清单（静态提取自当前仓内冻结原件）

> 本节区分冻结页面直接消费的字段与锁定服务端的附加协议。Plan 1 对照 [冻结页面](../../assets/webfrontend.html) 和锁定版 `internal/{controlplane,rpc}` 的源码、同包测试完成契约确认。保持页面字节不变，协议字段由 Rust 适配。

#### A. 通用传输、鉴权与安全头

| 维度 | 客户端发送 / 期望契约 | 服务端实现要求 |
|---|---|---|
| 凭证形态 | ① URL Query `?token=<tok>`（首跳与未换票兜底；303 后页面仍会附带空值 `?token=`）；② Cookie `seek_web_token`（首跳 303 写入，后续 `fetch`/`EventSource` 同源自动携带）；③ `Authorization: Bearer <tok>`（脚本面） | 优先级 `?token=` > `Bearer` > Cookie；空值 `?token=` 须穿透到后续凭据，非空凭据错误不降级；全分支 `subtle` 恒定时间比较；根页面可匿名加载，受保护的数据端点未鉴权时返回 `401` JSON `{"error": ...}` |
| 首跳换票 | `GET /?token=<valid>`，横幅链接对 token 作百分号编码 | 返回 `303 See Other` 和 `Location: /`，设置 `seek_web_token`、`Path=/`、`HttpOnly`、`SameSite=Lax`（仅 TLS 加 `Secure`）。普通值原样写入 Cookie。含 Cookie 不允许的字节或以 `~b64.` 开头的值，使用 `~b64.` 加无填充的 URL-safe Base64。该表示仅用于 Cookie 签发和比较，文件、查询解码后、Bearer 和写闸均使用原值。 |
| 写面 CSRF 闸 | 浏览器 `POST /msg`、`POST /voice` 走 Cookie 时自动带 `Origin`；非浏览器客户端可带 `X-Seek-Token` | Cookie 鉴权写请求优先校验非空 `X-Seek-Token`，错误即 `403`。未提供时要求同源 `Origin` |
| 会话身份 | `X-Seek-Conversation: <uuid>`（`fetch`）或 `?conv=<uuid>`（`EventSource`），正则 `^[A-Za-z0-9._-]{1,64}$`；缺省回退 `web:default` | 先取非空会话头，再取 `conv` 查询参数，均缺省时使用 `web:default`。非法 conv 返 `400`；按 `ConvID("web", native)` 严格隔离绑定与 SSE 订阅 |
| 安全与压缩头 | 整页内联 `<script>`/`<style>`，零外部 CDN；SSE 不可被缓冲或压缩 | `Host` 白名单（loopback + CGNAT，否则 `403`）；CSP 携带内联块 SHA-256 hash；`gzip` 仅压缩文本，旁路 `/events` |

#### B. HTTP 端点清单（7 条）

| 方法与路径 | 查询 / 头 / 请求体 | 状态码与响应 JSON / 流契约 |
|---|---|---|
| `GET /` | 可选 `?token=<tok>` | 合法 `?token=` → `303 /` + `Set-Cookie`；否则 `200 text/html; charset=utf-8` 嵌入 `assets/webfrontend.html`；非 `/` 路径 `404` |
| `GET /state` | 需鉴权，会话按 A 解析 | `200` `{"bound": bool, "project": string, "session": string}`（未绑定时 `bound: false`） |
| `POST /msg` | 需鉴权 + Cookie 过 `write_gate`，会话按 A 解析；JSON `{"text": string}`（≤ 64 KiB） | `202` `{"ok": true}`；支持普通文本与 `/bind`/`/projects`/`/switch`/`/new`/`/cancel` 透传 |
| `GET /events` | 需鉴权，会话按 A 解析，可选 `topic=subagents` | 非法 topic 或 topic 模式下 conv 未绑定 → `400` JSON；成功 → `200 text/event-stream`（`Cache-Control: no-cache`, `X-Accel-Buffering: no`, 首帧 `retry: 3000\n\n`, 15s `: ping\n\n`） |
| `POST /rpc` | 需鉴权；页面发送 `Content-Type: application/json`；单条 JSON-RPC 2.0 对象（≤ 1 MiB） | 非 POST `405`；超 1 MiB `413`；合法通知不分发，返 `204`（显式 `id:null` 仍属调用）；其余（含解析/方法/业务错）`200` 标准 JSON-RPC 2.0 响应 |
| `GET /subagents` | 需鉴权，会话按 A 解析（必须已绑定项目，否则 `400`）；可选 `?parent=<sid>` 或 `?sub=<sub_sid>`（`sub` 优先） | 列表模式：`200` `Subagent[]`（空列表输出 `[]`；前端关注字段：`sub_sid`, `parent_sid`, `type`, `description`, `status` ∈ `active\|completed\|failed\|killed\|orphaned\|promoted`, `background`, `notified`, `started_at` RFC3339, `tokens: {prompt, completion, cache_hit}` 其中 `tokens` 内三项数字不可省略）；详情模式：`200` `{"sub": Subagent, "last_assistant": string}`（缺失 `404`） |
| `POST /voice` | 仅语音启用时挂载。鉴权与写闸同 `/msg`，会话按 A 解析。设备头 `X-Seek-Device`、事件头 `X-Seek-Voice-Event` 必填。页面发送 WAV，服务端接受 PCM16 WAV 与 Ogg Opus | 超过 8 MiB 返 `413`，队列满返 `503`，入队返 `202` 和 `{ok, event}`。通过对应 Web 会话的 SSE 回传 `voice` / `voice-error` 和回复 |

#### C. SSE 事件族清单（`GET /events`）

| SSE `event:` 名 | 触发源 | `data:` JSON 契约 | 消费行为（冻结前端） |
|---|---|---|---|
| （默认无 `event:`） | `WebFrontend::send` | `{"conv": string, "text": string, "run"?: string, "session_id"?: string}` | 有 `run` 时整泡替换为权威终文并关流式态；有 `session_id` 时更新顶栏短 sid；刷新 `/state` |
| `delta` | `SendStream(text_delta)`（跳过 reasoning） | `{"run": string, "text": string}` | 按 `run` 聚合进当前文本块，rAF 合帧渲染 |
| `tool` | `SendStream(tool_start \| tool_end)` | `{"run": string, "id": string, "name": string, "phase": "start"\|"end", "ok"?: bool}` | 按 `id` 幂等渲染单行状态（`⚙`/`✔`/`✘`），不传 args/result |
| `usage` | `SendStream(turn_end)` | `{"run": string, "prompt": int, "completion": int, "cache_hit": int, "cost_usd": float}` | 顶栏累加 tokens 与服务端计价 `cost_usd` |
| `subagents` | `?topic=subagents` 共享 `Follower` | `{"topic": "subagents", "event": string, "sub": Subagent}` | 同一连接保留聊天帧，按 `sub_sid` 合并列表，若详情打开同 `sub_sid` 则拉刷新 |
| `voice` | `VoiceFrontend` ASR 成功 | `{"text": string}` | 在聊天流回显用户语音转写气泡（`you`） |
| `voice-error` | `VoiceFrontend` ASR 失败 | `{"error": string}` | 在聊天流显示灰色提示气泡（`hint`） |

**回复归属**　Router 对每个普通请求调用一次 `Frontend::for_run()`。Web 返回共享订阅、独立保存本次 run 的发送端，流式事件及成功、失败或取消终答都走该发送端。即使同一会话的下一轮已开始，上一轮终答也只关闭自己的气泡。普通指令回复和 `WebPush` 语音推送不消费文字 run。未实现该可选接口的前端继续使用原发送端。

#### D. `POST /rpc` 页面直接消费方法与完整注册方法集

| 方法名 | 前端调用点 | 请求 `params` | 响应 `result` 核心字段（前端依赖） |
|---|---|---|---|
| `session/list` | 会话浏览器 / 统计选择器 | `{}` | `{sessions: [{sid, title, last_at, turns, model}]}` |
| `session/get` | 会话详情元信息行 | `{sid}` | `{header: {model, cwd, ...}, turns, cumulative_usage: {prompt_tokens, completion_tokens, ...}}` |
| `session/messages` | 会话消息分页（50/页） | `{sid, limit, cursor?}` | `{messages: [{role, content, tool_calls?: [{function: {name, arguments}}], tool_call_id?}], next_cursor?}` |
| `memory/projects` | 记忆浏览器项目下拉 | `{}` | `{projects: [{project_id, memories, last_active_at}]}` |
| `memory/list` | 记忆条目列表 | `{project_id}` | `{memories: [{name, tagline, pinned, stale, updated_at}]}` |
| `memory/get` | 记忆详情 | `{project_id, name}` | `{name, tagline, content, tags, created_at, updated_at, recall_count, pinned, stale, auto_sourced}` |
| `stats/cache` | 统计视图卡片 | `{sid}` | `{sid, model, hit_ratio, cost_usd, usage: {prompt_tokens, completion_tokens, total_tokens, prompt_cache_hit_tokens, prompt_cache_miss_tokens}}` |
| `project/list` · `project/get` · `hooks/list` · `hooks/audit/tail` · `stats/friction` | 完整资产面（与 `servecli` 同挂） | 见 Plan 2 各方法契约 | 均保持只读与 `-32001..-32005` 错误码规范 |

### 3.2 跨 Crate 与对 M6 暴露面

| Crate / 模块 | 能力 | Rust 语义与验证要求 |
|---|---|---|
| `arbitrate-surfaces::rpc` | `Registry`、`Request`/`Response`/`Error`/`Code*`、`StdioServer`、`methods::{Sessions, Memories, Projects, Hooks, Stats}` | Stdio 冻结 3 方法；资产面 12 只读方法可挂载于 `WebFrontend`；零状态写副作用 |
| `arbitrate-surfaces::acp` | `Server`、`Backend` trait、`AnchorSession`/`Reanchorer`、`headless::{yolo_from_env, provider_model_from_env}` | 串行读循环 + 同步登记 cancel 防 `set_config_option` 竞态；`Reanchorer` 解耦 `permission::Policy` |
| `arbitrate-surfaces::controlplane` | `Frontend`/`StreamSender`、`ConvID`、`BindingStore`、`Executor`、`Router`、`Serve`/`exit_code`、`WebFrontend`、`VoiceFrontend`、`Speaker`、`FakeFrontend`、`#[cfg(feature = "feishu")] feishu` | `Executor` 跨平台进程树清理与单次自愈；Web 与 Voice 联合满足 §3.1 契约；Speaker 适配 Router 回复和 M4 调度通知 |
| `arbitrate-agent::dream` | `Dreamer`、`DreamInput`、`build_dream_user_message` | 由 agent 调用 `distill::ChatClient`，复用 `arbitrate-state::soul` 的存储与格式化，保持 state 无网络依赖 |
| `arbitrate`（bin） | `keys` / `serve` 预分发子命令、`acp` 位置车道、`-rpc` / `-dream` / `-dream-write` / `-benchmark` / `-benchmark-out` 顶层入口 | 严格遵守 [CLI 源码审计](../cli-source-audit.md)；M6 直接调用 `arbitrate -benchmark` 与 `arbitrate serve` 做全量验收 |

**Benchmark 与 M6 的交接**　Plan 4 在隔离的临时仓库或专用工作树中执行会修改文件的预设，保护原工作区、索引和未提交内容。成功、失败或取消时只清理本次创建的资源。按锁定版 `cmd/seek/benchmark.go` 及 `benchmark_test.go` 固化报告，保留 `cache_hit_ratio_after_turn_5`（第 6 轮起增量命中率）等原始 JSON 字段。[M6 验收](m6-acceptance-release.md)以 Plan 4 的原始 JSON 为输入。内存、锁定成本和构建版本作为归档补充信息，由 M6 验收衔接，不改写原始字段。

---

## 4. Rust 技术映射与行为偏差登记

| Go 机制 / 上游做法 | Rust 映射 | 偏差 / 强化说明 |
|---|---|---|
| `net/http` + `http.Flusher` + `compress/gzip` | `hyper` + `hyper-util` + `http` + `http-body-util` + `flate2`（复用 `Cargo.lock` 既有纯 Rust 依赖） | 零新增 C-sys 依赖（`D05`）；显式流式 body 替代 `http.Flusher` 保证 SSE 每帧即时刷出且绕过 gzip |
| `//go:build feishu` + `buildtags_test.go` | 可选 Cargo feature `feishu` | 保留锁定版的占位与渠道隔离。默认特性解析和显式启用分别由 Plan 1、7 验证，既有依赖图检查继续约束声明边界。 |
| `bindings.json` / `voice-usage.jsonl` 上游 JSON 形状 | Rust 自有 `schema_version = 1` + `i64` Unix 秒（UTC），放 `~/.arbitrate/serve/` | **契约性偏差（`D01`/`D05`）**：不读取 `~/.seek/serve/`；未知版本或损坏显式报错 |
| `stats/cache` 按当前时段费率重算 `cost_usd` | 服务端根据头记录的模型、累计用量和查询时费率估算，前端直接展示 | 与锁定源码 `methods/stats.go::cache` 一致。D04 的 `cumulative_cost_usd` 仍按轮锁定，查询不改写账本，跨时段或换模后两者可不同 |
| `benchmarkPresets` 读写 Go 文件并执行 `go test` / `go vet` | Rust/Cargo 预设任务：在隔离副本中读写 Rust 文件并执行 `cargo test --locked` / `cargo check --locked` | **遵循零 Go 依赖红线（总纲约束 11）**：自举基准测试彻底面向 Rust 工程，保持相同指标与阈值结构 |
| `servecli` 路径 `~/.seek/serve/` 与 `deploy/seek-serve.plist` | `~/.arbitrate/serve/` 与 `deploy/arbitrate-serve.plist` / `scripts/install-serve.sh`（默认 `arbitrate`） | 品牌与路径按约束 4/10/13 适配；前端 `webfrontend.html`、协议头 `X-Seek-*`、`seek_web_token` 与 `SEEK_*` 环境变量按约束 10/13 原样保留 |
| ACP 工作目录 | 按 `session/new` 的 `cwd` 对齐进程目录、权限策略和会话运行时 | 保持单进程单会话约束，确保在途任务和项目状态不会跨目录混用 |

---

## 5. 风险与对策（阶段内）

| 风险 | 等级 | 对策 |
|---|---|---|
| **冻结前端 DTO 细微字段/时间格式偏差**（如 Rust 磁盘存 `i64` Unix 秒而前端直接调用 `new Date(s.last_at)` / `new Date(s.started_at)` / `new Date(p.last_active_at)`，或空列表输出 `null`、`tokens` 内字段省略导致 `"undefined"`） | 高 | 所有返回给冻结前端的接口 DTO（`session/list`、`memory/projects`、`memory/list`、`memory/get`、`GET /subagents`、`/events?topic=subagents`）统一将 `i64` 秒格式化为标准 RFC3339 字符串（纯 `std`），空数组一律输出 `[]`，`Subagent.tokens` 三项整数字段无条件输出，并写专项反序列化与 JS 兼容格式断言 |
| **SSE 缓冲、慢客户端阻塞或断线泄漏 `Follower`** | 高 | `/events` 显式绕过 gzip 并逐帧刷新；conv 通道固定 16 缓冲满即丢、topic 通道固定 256 采用 drop-oldest；`topicFollow` 按引用计数自动停止后台轮询，单元测试验证客户端断连后轮询任务归零 |
| **Web 访问控制与内容安全** | 高 | 以 §3.1 A 的规则交叉核对所有入口，包括匿名根页面、错误凭据、Cookie 写请求及语音挂载，确保 Web 和语音共用同一套保护。 |
| **`Executor` 跨平台子进程泄漏与信号排空死锁** | 中高 | 复用 M2 `bgjob` 已验证的 Unix 进程组 `killpg` 与 Windows Job Object 机制；`Serve` 三阶段超时预算严格受限（测试注入短超时验证 `DrainWait`/`HandlerGrace` 及 `ExitCode` 0/1/2） |
| **跨计划接线遗漏** | 中 | Plan 1 明确公共接口，入口所属计划完成生产接线并维护共享断言，Plan 8 复核组合路由、M4 移交和五入口联动。 |
| **`controlplane` 体量集中导致单 PR 评审过重** | 中 | 将 `controlplane` 拆分为 Plan 5（核心引擎）、Plan 6（WebFrontend）、Plan 7（Voice/Speaker/feishu/servecli）三份独立计划，每份有独立测试闭环 |

---

## 6. 工作量估计（粗）

上游参考有效规模约 **8.3k 源码行** + **13.5k 测试行** + **1.3k 行冻结 HTML 契约**。按批次粗估占比：

- **M5.0 前置契约、依赖与骨架（Plan 1）**：~6%
- **M5.1 批 A：`keys` + `-rpc` + 12 项资产面 RPC（Plan 2）**：~18%
- **M5.2 批 B：ACP 协议与 `arbitrate acp`（Plan 3）**：~12%
- **M5.3 批 C：`-dream` + `-benchmark`（Plan 4）**：~10%
- **M5.4a 批 D1：`controlplane` 核心引擎（Plan 5）**：~18%
- **M5.4b 批 D2：`WebFrontend` 全套（Plan 6）**：~18%
- **M5.5 批 E：`VoiceFrontend` + `Speaker` + `feishu` + `servecli`（Plan 7）**：~12%
- **M5.6 阶段集成验收与手测收口（Plan 8）**：~6%

---

## 7. 依赖与并行开发顺序

八份执行计划按下表安排。波次标示可并行的工作，实际启动以各自前置依赖为准，也可按 Plan 1–8 串行推进。

| 波次 | 计划 | 前置依赖 | 主要落点与交接 |
| --- | --- | --- | --- |
| 0 | Plan 1 | M4 已签收 | surfaces 依赖及公共类型、服务存储契约、根 CLI 分发约定、冻结页面契约清单 |
| 1 | Plan 2 | Plan 1 | surfaces 的 RPC、根 CLI 的 keys 与 RPC。交付只读方法集供 Plan 6、7 使用 |
| 1 | Plan 3 | Plan 1 | surfaces 的 ACP、根 CLI 的 ACP 装配，复用 M4 守卫 |
| 1 | Plan 4 | Plan 1 | agent 的 dream、根 CLI 的 dream 与 benchmark，交付 M6 报告契约 |
| 1 | Plan 5 | Plan 1 | controlplane 核心和替身，提供可选回复播报端口，子进程复用 M4 扫描门控 |
| 2 | Plan 6 | Plan 2、5 | Web 服务、SSE 和只读 RPC 承载，交付语音挂载和按会话推送能力 |
| 2 | Plan 7 | Plan 5 后可先做 Speaker 与渠道占位，Plan 6 合入后完成 Voice 和 serve | 消费 Router、Web 和调度回调，交付真实服务装配及部署样例 |
| 3 | Plan 8 | Plan 1–7 全部汇合 | 五入口联调、组合路由、跨计划契约与阶段签收 |

**并行合入**　根 CLI 分发、模块导出、依赖清单和占位测试由涉及的计划共同维护。合入时核对已交付入口与本次改动，保留其他分支的有效行为。共享接口需变更时同步核对消费方，不能留到 Plan 8 才首次接线。

**验证分工**　按[计划评审规范](../workflows/plan-review.md#执行计划的本地验收范围)在执行计划中确定本地范围。Plan 1–7 覆盖本计划及关联影响，风险要求时扩大到全工作区。Plan 8 在最终集成版本执行本地全工作区回归及阶段专项。各代码 PR 的三平台全工作区 CI 保持不变。

## Review Status

- **状态**：已通过（已冻结，冻结范围仅为 M5 阶段拆分）。可推进编写 Plan 1 执行计划；各执行计划仍须单独评审、冻结并按授权实施。
- **计划基线**：正文第 1–377 行（含末行 LF，排除本节及前置空行），SHA-256 为 `6cdea3d55e424382bced89a32a15625050d1789cfd3276aafcecd1502799c7d2`（前序首评基线为 `a5d099b` / `759082bfffa383c30be41cd36efd4c86d9c383d09d5288ddcd8f2df03810a664`）。
- **本次阶段**：独立全量复评（基于 `a5d099b` 首评版本与最新工作流 V1.4）
- **轮次**：正式完整评审 2/3、增量评审 1/2、根因分析 1/1、再次增量评审 1/2（首评已记录于 `a5d099b`）；独立全量复评 2/3（起点 `a5d099b` `759082b`，第 1 轮核对 `assets/webfrontend.html`、Rust 工作区/`Cargo.lock` 与锁定上游发现 2 项 P1 `M5-R10`/`M5-R11` 及 3 处 DTO 精度缺口并修正，第 2 轮复核修正后全文、全部 31 处相对链接/4 处锚点及新基线无遗漏与冲突）。
- **评审基线**：Rust `main @ a0e6649`、分支 `docs/m5-m6-plans @ 5eb8552`；本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`；对照总纲 Global Constraints 1–14、`DECISIONS.md`（`D01`–`D21`）、`cli-source-audit.md`、`tests/dependency_graph.rs`、`Cargo.toml`/`Cargo.lock`、`assets/webfrontend.html`、`src/cli/{mod,headless,help}.rs`、`tests/cli_scaffold.rs` 及 M4 归档静态核对。
- **功能覆盖**：§2 完整覆盖 `internal/{keyscli,rpc,acp,controlplane,servecli}`、`internal/memory/dream.go`、`cmd/seek/{main,dream,benchmark}.go` 与相关部署样例，粒度划分为 8 份子计划（6%–18%/份）；§3.1 对照冻结 `assets/webfrontend.html`（1,267 行）核实全部 7 条 HTTP 端点、7 类 SSE 事件、7 项页面调用 RPC + 5 项完整资产面 RPC、请求头与安全边界零遗漏；M6 范围与 M6 后协议演进按 §1 与 `docs/deferred.md` 边界清晰隔离。
- **完整评审覆盖及复核**：已完成。
- **已解决 P0/P1**：
  - 首评已解决：`M5-R01`（M4 基线与三处移交接口）、`R02`（真实 CLI 接线与占位迁移）、`R03`（Router/Web/语音/调度回调边界）、`R04`（Benchmark 隔离）、`R06`/`R07`（并行合入与分级验证）、`R08`（ACP 会话与父子守卫）、`R09`（只读 RPC/语音降级/鉴权/多来源筛选）。
  - 本次独立复评新增解决：`M5-R10`（§1 约束 1、§2 Plan 1：更正 `Cargo.lock` 依赖边界——明确 `hyper` 当前仅解析 `client`，Plan 1 启用 `hyper` `server+http1` 将向 `Cargo.lock` 引入纯 Rust `httpdate` 并避免拉入 `h2`，同时一次性启用 `tokio/{net,io-std}` 与 `serde_json/raw_value` 防 Wave 1 争改清单）；`M5-R11`（§2 Plan 1：纠正“保留分发顺序”表述，明确 Plan 1 须重构当前反向的 `src/cli/mod.rs` 分流顺序为 `-dream → autopilot → benchmark → RPC → ACP → goal`、将 `acp` 位置识别改为 `flags.positional.first()` 并在 `src/cli/subcommands/mod.rs` 补齐 `keys`/`serve` 所需的退出码与零重复打印通道）；顺手收紧 §2 Plan 2 / §3.1 / §5 的冻结前端 DTO 细节（空 `?token=` 穿透、`DiskToolCall` 扁平转嵌套、空数组 `[]`、`Subagent.tokens` 三项整数字段不省略、`memory/projects` 纳入 RFC3339 风险项）。
- **未解决 P0/P1**：无。
- **延后 P2**：R05 的 M5 报告契约已在 §3.2 校正，[M6 草案](m6-acceptance-release.md)中的旧字段与归档元数据归属留待 M6 评审同步；`docs/MIGRATION.md` 中 M5 状态行由 `占位概要` 更新为阶段拆分入口留待合入同步。
- **结论**：**通过（已冻结）**。具备编写 Plan 1 执行计划的前置条件；实施须待各执行计划完成评审冻结并获用户授权。
