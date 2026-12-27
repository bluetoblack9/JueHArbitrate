# M5 — 表面（rpc / acp / serve）+ 运维（keys / dream / benchmark）（详细拆分初版）

> **状态**：**早期详细拆分初版**（提前拆解，尚未进入 M5 正式开工与冻结评审）。当前代码基线暂定为 `main @ 2d6aa0278c81504b39e95541bf473566f02ba75c`（简称 `2d6aa02`，对应 M4 Plan 3 完成合并 PR #30 `7d1b726` / 实现 `02fffef` 及 CI 缓存优化 PR #31 `2d6aa02`；M4 Plan 4–6 尚未落地）。正式开工前须按届时 `main` SHA 与 M4 全量签收终态回溯核对 M4 依赖缝隙并执行独立计划评审。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约见其 Global Constraints 1–14，本文隐含包含）· 前置参考：[m2-headless-agent.md](m2-headless-agent.md) · [m3-tui.md](m3-tui.md) · [m4-orchestration.md](m4-orchestration.md) · [DECISIONS.md](../DECISIONS.md)（`D01`–`D21`）· [CLI 源码审计](../cli-source-audit.md)。
> 源码参照：本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（`v0.12.0-5-gcb27b90`，与 [UPSTREAM-REFERENCE.txt](../../UPSTREAM-REFERENCE.txt) 一致），只读静态核对；不编译、不运行 Go 代码，不兼容旧 Go 项目文件与记录。
> **并行开发标注说明**：本文 §2 与 §7 显式标注各子计划之间的强/弱依赖关系、文件边界与可并行开发波次（Wave 0–3），供后续采用多分支/多 worktree 并行实施时直接参考。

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
   - `arbitrate-surfaces` 在 M2 仅依赖 `arbitrate-core` 与 `arbitrate-state`（供 `sessionexport`）；M5 按 [tests/dependency_graph.rs](../../tests/dependency_graph.rs) 允许表扩展接入 `arbitrate-tools`、`arbitrate-deepseek`、`arbitrate-llm`、`arbitrate-agent`，**始终禁止 `arbitrate-surfaces` 与 `arbitrate-tui` 互相依赖**。
   - HTTP/SSE 服务端优先复用 `Cargo.lock` 既有纯 Rust 依赖栈（`hyper`、`hyper-util`、`http`、`http-body-util`、`tokio`、`flate2`、`subtle`、`sha2`、`base64`、`getrandom`/`rand`），不引入任何破坏 Linux musl 静态二进制的 C-sys crate；`cargo deny --workspace --locked check` 与 `serde_json` 禁 `preserve_order`（`D03`）持续生效。
   - 聊天渠道 SDK 隔离（镜像上游 D-F1 `buildtags_test.go`）：`feishu` 等第三方外部通道适配器仅挂在可选 Cargo feature（如 `feature = "feishu"`）之后，默认构建零额外通道 SDK 依赖，并在 `tests/dependency_graph.rs` 中机械断言默认构建排除该 feature。
2. **冻结 `assets/webfrontend.html` 契约适配与原样保留（约束 10，`D18`）**：
   - `assets/webfrontend.html` 保持字节零改动，由 `include_str!` / `include_bytes!` 编译期嵌入（零 Node 构建链）。
   - 页面内的 HTTP 路由、Query/Header 名（`X-Seek-Conversation`、`X-Seek-Token`、`X-Seek-Device`、`X-Seek-Voice-Event`、`seek_web_token` Cookie）、SSE 命名事件（`delta`/`tool`/`usage`/`subagents`/`voice`/`voice-error`）与 `POST /rpc` 方法及 JSON 字段名作为**服务端对外接口 DTO 契约**由 Rust 适配层满足；磁盘持久化继续使用 Rust 自有 `schema_version = 1` 格式，绝不因前端 DTO 倒退回 Go 磁盘布局。
3. **远程控制面安全边界不简化（约束 7、8）**：
   - **绑定地址硬门控（`checkWebAddr`）**：仅允许本机 loopback（`127.0.0.1`、`127.0.0.0/8`、`::1`、`localhost`）与 Tailscale CGNAT（`100.64.0.0/10`）；明确拒绝 `0.0.0.0`、`::`、空主机、任意 LAN/公网 IP 及普通主机名，启动前置失败（`exit 2`），绝不静默回退默认地址。
   - **三层 Web 安全防护**：① `gateHost`（DNS-rebinding `Host` 白名单，包在所有路由最外层）；② 三形态恒定时间（`subtle::ConstantTimeEq`）Token 鉴权（`?token=` > `Authorization: Bearer` > HttpOnly `seek_web_token` Cookie，非空错误凭证不降级），`GET /?token=<valid>` 303 换票写 Cookie 并清洗 URL；③ 写面 CSRF 闸（`POST /msg`、`POST /voice` 持 Cookie 鉴权时必须附带同源 `Origin` 或有效 `X-Seek-Token`）；④ `withCSP`（启动期按嵌入 HTML 实际 `<script>`/`<style>` 内容计算 SHA-256 hash 钉死 CSP）与 `withGzip`（文本响应压缩，SSE 旁路不压缩并逐帧 flush + `X-Accel-Buffering: no`）。
   - Token 文件 `~/.arbitrate/serve/web.token` 以 `0600`（父目录 `0700`）原子创建，长度 ≥ 16 字符（生成 24 字节 CSPRNG → 48 hex）。
4. **ACP 无人值守安全与双锚定契约（约束 1、7，`D19`）**：
   - `arbitrate acp` 为位置入口车道（参数在 `acp` 后终止解析），通过 `SEEK_ACP_PROVIDER` / `SEEK_ACP_MODEL` / `SEEK_ACP_YOLO`（真值 `1|true|yes|on`）与 `SEEK_ACP_LOG`（仅原始协议 trace，写错不干扰协议流）控制行为；启动时不触发 TTY 向导、Windows PATH 提示或 TUI，且跳过启动自动 cron tick。
   - `session/new` 的 `cwd` 执行**双锚定**：同时调用 `Policy::reanchor(cwd)`（覆盖 `read`/`edit`/`write`/`bash`）与 `std::env::set_current_dir(cwd)`（覆盖 `grep`/`list_dir`/`git`）。
   - `SEEK_ACP_YOLO` 仅作用于 `acp` 车道（不影响 TUI/print），开启时放开本地 `PrefYolo`，但**必须在主 `bash` 工具及子代理执行器上同步挂载与 M4 `goal`/`autopilot` 共享的 `IsRemoteMutating` 守卫**，持续阻断 `git push`/`git remote` 写操作/`gh pr|repo|release|api` 等远端变更。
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
  - 根 binary `src/cli/` 接线：`keys`、`serve`、`-rpc`、`acp`、`-dream`/`-dream-write`、`-benchmark`/`-benchmark-out`，解除全部 M5 stub，并将 `Speaker` 接入 M4 `routines` 的 `SpeakerDispatcher` 回调槽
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

**准入前提与可复用底座（基于当前 `2d6aa02` 核实，并注明 M4 Plan 4–6 待合入缝隙）**：

- **已存在于 `2d6aa02` 可直接复用**：
  - `arbitrate-core`：`ServeConfig`（`projects`/`max_concurrency`/`yolo`/`web_addr`）、`Paths::serve_dir()`、`keymap::{all_actions, check, load}`、`pricing`/`cache::Tracker`、`types::*`、`projectmd`
  - `arbitrate-deepseek`：`asr`（`ASR_MAX_BYTES = 8 MiB`、`ASR_MAX_SECONDS = 120`）、`tts`（`TTS_MAX_BODY_BYTES = 64 KiB`、`TTS_VOICE_STELLA`/`TIDE`、`wav`/`pcm`）、`Client`、`OwnedFileResolver`
  - `arbitrate-state`：`session::{Store, read_messages_page}`、`memory::Project`、`soul::{Soul, LCandidate, merge_into_l, evaluate_pending}`、`subagents::{SubagentStore, Subagent, Follower, FollowPush, apply_event}`（已在 M4 Plan 3 专门解耦 `Manager` 供 M5 SSE 复用）
  - `arbitrate-tools`：`permission::Policy::reanchor`、`bgjob` 进程组/Windows Job 清理经验、`BashOptions.command_guard`
  - `arbitrate-agent`：`Agent::{prompt, prompt_files, set_lane}`、`SessionRuntime`、`hooksconfig::{load, TrustStore, AuditEntry}`、`friction`、`fileroute`、`distill::ChatClient`
  - `arbitrate-surfaces`：`sessionexport`
  - `src/cli/`：`args.rs` 已定义 `-rpc`/`-benchmark`/`-benchmark-out`/`-dream`/`-dream-write`/`-no-cron-tick`；`mod.rs` 已存在对应 stub 分发位
- **依赖 M4 Plan 4–6 补齐的 3 处缝隙（若提前并行开发 M5 须显式处理）**：
  1. `IsRemoteMutating` 守卫函数（M4 Plan 4 落位）：供 M5 Plan 3（`SEEK_ACP_YOLO`）共享复用；若提前并行，可在 `arbitrate-tools::permission` 或 `arbitrate-agent` 先抽公共纯函数并由 M4 Plan 4 与 M5 Plan 3 共用。
  2. `routines` 的 `SpeakerDispatcher` 回调槽（M4 Plan 5–6 落位）：供 M5 Plan 7 将 `controlplane::Speaker::speak_notification` 接入定时/交互语音播报；M5 Plan 7 可先独立实现并验证 `Speaker` 本体，待 M4 Plan 6 落地后再补一行装配接线。
  3. `--no-cron-tick` 生产行为（M4 Plan 6 落位）：`Executor` 传给子进程 `arbitrate -p ... --json --no-cron-tick`，CLI flag 当前已存在于 `args.rs`，仅等待 M4 Plan 6 接通自动 tick 时生效。

---

## 2. 工作分解（WBS）

```text
M5
├── M5.0 前置契约、冻结前端契约锁定、依赖与 Schema 规范（Plan 1，阻塞 Wave 1）
│
├── ═══ Wave 1（M5.0 完成后，以下 4 条泳道文件完全正交，可并行开发！）═══
│   ├── M5.1 批A [并行泳道 1]：keyscli + Stdio JSON-RPC (-rpc) + 资产面 12 项只读 RPC 方法（Plan 2）
│   ├── M5.2 批B [并行泳道 2]：ACP 协议栈 + arbitrate acp 入口与双锚定/换模（Plan 3）
│   ├── M5.3 批C [并行泳道 3]：运维双入口 -dream/-dream-write 与 -benchmark（Plan 4）
│   └── M5.4a 批D1 [并行泳道 4]：controlplane 核心引擎（Frontend/Bindings/Executor/Router/Serve/Fake）（Plan 5）
│
├── ═══ Wave 2（依赖 Wave 1，两条泳道可高度并行）═══
│   ├── M5.4b 批D2 [并行泳道 5]：WebFrontend 全量（鉴权/Host/CSP/Gzip/SSE/Subagents/Topic/POST /rpc）（Plan 6，依赖 Plan 2 + Plan 5）
│   └── M5.5 批E [并行泳道 6]：VoiceFrontend(ASR) + Speaker(TTS) + feishu 特性门控 + servecli 装配与部署样例（Plan 7，Speaker/feishu 可与 Plan 6 并行，Voice/servecli 在 Plan 6 后收口）
│
└── ═══ Wave 3（串行集成验收）═══
    └── M5.6 阶段集成验收：解除全部 M5 stub、五入口端到端、依赖/musl 门禁与浏览器/Zed 手测清单（Plan 8，依赖 Plan 1–7）
```

**批序与并行开发说明**：

- **Wave 0（Plan 1 / M5.0）必须先行**：在 `arbitrate-surfaces` 内锁定 HTTP 依赖栈、JSON-RPC 2.0 `Registry` / `Error` 公共类型、`controlplane` `Frontend`/`StreamSender`/`ConvID`/`Inbound`/`Reply`/`RunEvent` 端口契约以及冻结前端接口清单，并记录 `bindings.json` / `voice-usage.jsonl` schema v1。完成后 Wave 1 四条泳道即可完全解耦。
- **Wave 1 四路并行（Plan 2 / Plan 3 / Plan 4 / Plan 5）**：
  - **Plan 2** 独占 `crates/arbitrate-surfaces/src/rpc/*` 与 `src/cli/{rpc.rs,subcommands/keys.rs}`；
  - **Plan 3** 独占 `crates/arbitrate-surfaces/src/acp/*` 与 `src/cli/acp.rs`；
  - **Plan 4** 独占 `crates/arbitrate-agent/src/dream.rs` 与 `src/cli/{dream.rs,benchmark.rs}`（**完全不触碰 `arbitrate-surfaces`**，与其它计划零冲突）；
  - **Plan 5** 独占 `crates/arbitrate-surfaces/src/controlplane/{frontend,bindings,executor*,router,serve,fake}.rs`；
  - 四条泳道仅在合入 `src/cli/mod.rs` 注册入口与 `crates/arbitrate-surfaces/src/lib.rs` 导出模块时存在 1–3 行机械合并点，极适合并行开发。
- **Wave 2 两路协作（Plan 6 / Plan 7）**：
  - **Plan 6** 依赖 Plan 2（`rpc::methods`）与 Plan 5（`controlplane` 核心），独占 `webfrontend*.rs`；
  - **Plan 7** 中的 `Speaker`（TTS 合成/限流/播放/日志）与 `feishu` 特性门控不依赖 Plan 6，可与 Plan 6 **同步并行开发**；`VoiceFrontend::attach(web)` 与 `servecli` 最终装配在 Plan 6 合并后接入。
- **Wave 3（Plan 8 / M5.6）串行收口**：统一跑通五入口集成测试、`tests/cli_contract.rs`、`tests/dependency_graph.rs`、三平台 CI 与手测清单。

---

### M5.0 前置契约、冻结前端契约与底座准备（Plan 1）

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| 冻结 `webfrontend.html` 客户端契约正式归档 | 以本文 §3.1 静态提取的完整端点、认证、CSRF、SSE 事件、topic 与 12 项 `/rpc` 契约为准，形成可供 Plan 2/5/6/7 共享的权威断言基线 | 逐条对照 `assets/webfrontend.html`（1,267 行）零遗漏，且 `assets/webfrontend.html` SHA-256 保持不变（`tests/assets.rs` 通过） |
| `arbitrate-surfaces` 依赖与 HTTP 栈选型锁定 | 更新 `crates/arbitrate-surfaces/Cargo.toml`：引入 workspace 内允许的 `arbitrate-{tools,deepseek,llm,agent}` 及 `Cargo.lock` 既有纯 Rust HTTP/安全/压缩依赖（`hyper`、`hyper-util`、`http`、`http-body-util`、`tokio`、`flate2`、`subtle`、`sha2`、`base64`、`rand`）；确认零新增 C-sys crate；扩展 `tests/dependency_graph.rs` 校验 `surfaces` 与 `tui` 互不依赖且默认构建排除 `feishu` feature | `cargo check --workspace --locked`、`cargo deny --workspace --locked check`、`tests/dependency_graph.rs` 全绿 |
| 跨泳道公共端口与类型骨架 | 在 `arbitrate-surfaces` 固化两套最小公共骨架供 Wave 1 并行消费：① `rpc::{Error, Request, Response, Registry, Code*}` 协议骨架；② `controlplane::{Frontend, StreamSender, ConvID, Inbound, Reply, RunEvent}` 端口定义；③ `arbitrate-core::paths` 补充 `serve_token_path` / `serve_bindings_path` / `serve_voice_usage_path`（如尚未存在） | Wave 1 四个子计划可直接针对已冻结签名编译与编写单元测试 |
| M5 Rust 自有 Schema 草案定稿 | 定义 `bindings.json`（`schema_version = 1` + `i64` UTC）、`voice-usage.jsonl`（`schema_version = 1` + `i64` UTC）与纯文本 `web.token`（`0600`）格式边界、原子写与损坏处理策略（正式开工 PR 同步回写 [m2-state-schema.md](../m2-state-schema.md)） | Schema 字段、未知版本报错与损坏降级规则无歧义 |
| M4 依赖缝隙适配检查 | 核对 `IsRemoteMutating`（M4 Plan 4）、`SpeakerDispatcher`（M4 Plan 5–6）与 `-no-cron-tick`（M4 Plan 6）在当前 `main` 的落位状态；若提前并行，约定共享签名并预留集成位 | 明确当前基线 `2d6aa02` 下的临时桩或直连签名，避免后期返工 |

---

### M5.1 批 A：`keys` 子命令 + Stdio JSON-RPC `-rpc` + 资产面 12 项只读 RPC 方法（Plan 2 · 并行泳道 1）

> **并行属性**：完成 M5.0 后即可启动，**不依赖 M4 Plan 4–6**，可与 Plan 3、Plan 4、Plan 5 **完全并行**。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/keyscli/keyscli.go` | 160 | 157 | `src/cli/subcommands/keys.rs` | `arbitrate keys <list\|check\|actions>` 子命令 | `core::{keymap, paths}` | 严格对齐 [CLI 源码审计](../cli-source-audit.md) J3/J15：① 组级无参输出帮助到 stderr 并 **`exit 2`**，`keys help`/`-h` 输出 stdout + `exit 0`；② `keys list [--json]`（默认表格，`--json` 输出 JSONL 到 stdout），解析错误含 `-h` 走 `ErrUsage` → **`exit 2`**；③ `keys actions [--json]`（`--json` 输出 JSON 数组到 stdout），同 `ErrUsage` → **`exit 2`**；④ `keys check [path]` **无叶子帮助分支**（非 `-` 开头首个参数作路径，否则默认 `~/.arbitrate/keybindings.toml`，`-h` 等被忽略并执行真实校验），发现错误输出 stderr 并返回 `ErrUsage` → **`exit 2`** |
| `internal/rpc/registry.go` | 155 | 189 | `arbitrate-surfaces::rpc::registry` | 传输无关 JSON-RPC 2.0 `Registry`、信封与错误码模型 | `serde`, `serde_json` | 标准码 `-32700`（ParseError）、`-32600`（InvalidRequest）、`-32601`（MethodNotFound）、`-32602`（InvalidParams）、`-32603`（InternalError）；冻结应用码 `-32001`（SessionNotFound）、`-32002`（MemoryNotFound）、`-32003`（ProjectNotFound）、`-32004`（PermissionDenied 预留）、`-32005`（RateLimited）；`id` 保留 `RawValue` 原样回显（string/number/null），无 `id` 视为 notification；启动期注册、运行期只读并发分发 |
| `internal/rpc/server.go` | 371 | 257 | `arbitrate-surfaces::rpc::stdio` + `src/cli/rpc.rs` | `arbitrate -rpc` Stdio JSON-RPC 2.0 驱动服务 | `agent`, `state::session`, `core::{cache, pricing}` | **冻结 3 方法集合（不接资产面 Registry）**：`agent/prompt`（驱动 `Agent::prompt`，通过 `agent/event` notification 流式发射 `turn_start`/`text_delta`/`reasoning_delta`/`tool_start`/`tool_end`/`turn_end`/`error`，结束后持久化会话与锁定成本并返回结果）、`agent/info`（返回模型/yolo/session/turns/usage/locked cost）、`session/list`；按行 NDJSON 读写（4 MiB 行缓冲上限），写端加锁防通知与响应交错；启动提示打 stderr（`arbitrate rpc: listening on stdin (JSON-RPC 2.0)`），stdout 纯协议流 |
| `internal/rpc/methods/session.go` | 347 | 520 | `arbitrate-surfaces::rpc::methods::session` | 资产面会话只读方法（3 项） | `state::session`, `core::types` | 注册 `session/list`（返回 `{sessions: [{sid, title, last_at, turns, model, ...}]}`，标题取首条 user 消息单行截断，时间按 RFC3339 格式化供冻结前端 `new Date(...)` 解析）、`session/get`（校验 `sid` 非空且合法，缺失返 `-32001`，返回 `{header, turns, cumulative_usage, ...}`）、`session/messages`（复用 `Store::read_messages_page`，默认页大小 50、上限约束，返回 `{messages, next_cursor}`，消息投影符合前端 `appendMsg` 所需 `{role, content, tool_calls, tool_call_id}` 字段形状） |
| `internal/rpc/methods/memory.go` | 251 | 371 | `arbitrate-surfaces::rpc::methods::memory` | 资产面记忆只读方法（3 项） | `state::memory`, `core::paths` | 注册 `memory/projects`（扫描 `~/.arbitrate/projects/` 按 `last_active_at` 新→旧排序返回 `{projects: [{project_id, memories, last_active_at, ...}]}`，零写盘副作用）、`memory/list`（校验 16-hex `project_id`，缺失项目返 `-32003`，返回 `{memories: [{name, tagline, pinned, stale, updated_at, ...}]}`）、`memory/get`（缺失条目返 `-32002`，返回 `{name, tagline, content, tags, created_at, updated_at, recall_count, pinned, stale, auto_sourced}`）；时间戳输出 RFC3339 |
| `internal/rpc/methods/project.go` | 186 | 178 | `arbitrate-surfaces::rpc::methods::project` | 资产面项目只读方法（2 项） | `state::{memory, session}`, `core::{paths, projectmd}` | 注册 `project/list`（聚合项目记忆、会话计数与路径信息）、`project/get`（按 `project_id` 返回详情与 `projectmd` 摘要，缺失返 `-32003`） |
| `internal/rpc/methods/hooks.go` | 278 | 381 | `arbitrate-surfaces::rpc::methods::hooks` | 资产面钩子与审计只读方法（2 项） | `agent::hooksconfig`, `state::session`, `core::paths` | 注册 `hooks/list`（按项目或全局列出已生效钩子，未信任项目不暴露/不执行）、`hooks/audit/tail`（按 `limit`/`project_id`/`tool`/`denied` 过滤并返回最新尾段审计记录，只读不触发信任弹窗） |
| `internal/rpc/methods/stats.go` | 184 | 378 | `arbitrate-surfaces::rpc::methods::stats` | 资产面缓存/成本与摩擦只读方法（2 项） | `state::session`, `agent::friction`, `core::{pricing, types}` | 注册 `stats/cache`（空 `sid` 回退最新会话，缺失返 `-32001`，返回 `{sid, model, usage, hit_ratio, cost_usd}`；**服务端计算/返回成本，优先使用 Rust 锁定 `cumulative_cost_usd` 并与前端「client never prices」契约对齐**）、`stats/friction`（基于 `arbitrate-agent::friction` 折叠返回会话摩擦指标） |

**批 A 独立验收判据**：
- `tests/cli_keys.rs` 与 `tests/cli_contract.rs` 覆盖 `keys` 组及 `list`/`actions`/`check` 全部退出码（含 `exit 2` 与 `keys check -h` 特例）。
- `arbitrate-surfaces::rpc` 单元测试覆盖全部 12 项资产面方法（正常、参数无效 `-32602`、资源缺失 `-32001/-32002/-32003`、未知方法 `-32601`、非法 JSON `-32700`、通知无回包、RFC3339 时间与前端字段形状）。
- `tests/cli_rpc.rs` 驱动真实 `arbitrate -rpc` 进程经 mock HTTP provider 完成 `agent/info` → `agent/prompt`（断言 `agent/event` 通知流与会话落盘）→ `session/list` 端到端闭环。

---

### M5.2 批 B：ACP 协议栈与 `arbitrate acp` 入口（Plan 3 · 并行泳道 2）

> **并行属性**：完成 M5.0 后即可启动，可与 Plan 2、Plan 4、Plan 5 **并行开发**。仅 `SEEK_ACP_YOLO` 的 `IsRemoteMutating` 守卫与 M4 Plan 4 共享（可共用 `arbitrate-tools` / `arbitrate-agent` 公共守卫函数）。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/acp/headless.go` | 71 | 134 | `arbitrate-surfaces::acp::headless` | ACP 无头环境变量解析 | `std` | 解析 `SEEK_ACP_YOLO`（仅 `1\|true\|yes\|on`，忽略大小写与空白）、`SEEK_ACP_PROVIDER`、`SEEK_ACP_MODEL`（trim 后空串视为未设置）；可注入 `getenv` 闭包便于单测；严格限定仅在 `acp` 车道生效，绝不污染 TUI/print |
| `internal/acp/session.go` | 80 | 208 | `arbitrate-surfaces::acp::session` | `AnchorSession` 工作目录双锚定 | `core::paths` | 定义解耦 `Reanchorer` trait（`Policy::reanchor` 满足）；`anchor_session(cwd, reanchorer)` 对非空 `cwd` 校验目录存在与规范化，**同时执行 `reanchorer.reanchor(abs)` 与 `std::env::set_current_dir(&abs)`**；空 `cwd` 保持当前进程目录（Zed 兼容无副作用）；返回 `Anchor { abs, name (basename), project_id (16-hex) }` |
| `internal/acp/server.go` | 384 | 366 | `arbitrate-surfaces::acp::server` | ACP JSON-RPC 2.0 over newline-delimited stdio 传输与调度 | `tokio`, `serde_json` | 实现 `Backend` trait（`initialize` / `new_session` / `prompt` / `set_config_option`）与 `Server::serve` 串行读循环；支持 5 个方法：`initialize`（回传 `protocolVersion` 与 `agentCapabilities { loadSession: false, promptCapabilities: { image: true } }`）、`session/new`（返回 `sessionId` + `configOptions`）、`session/prompt`（**在串行分发层同步解析参数并登记 cancel token，再 spawn 异步任务执行，保证与 `set_config_option` 零竞态**，通过 `session/update` notification 推送增量，取消返 `stopReason: "cancelled"`）、`session/set_config_option`（任一 prompt 在途立即拒 `-32000`；仅接受 `select` 字符串值，拒绝布尔载荷 `-32602`）、`session/cancel`（触发对应会话 cancel）；未知请求返 `-32601`，未知通知静默忽略；写端加锁保帧完整 |
| `cmd/seek/main.go`（`acpLane`/`runACP`/`acpBackend`/`acpModelMenu`）+ `cmd/seek/acp_test.go` | ~260 | 611 | `src/cli/acp.rs` + `src/cli/mod.rs` | `arbitrate acp` 车道装配、模型下拉菜单、多模态与远端写守卫 | `surfaces::acp`, `agent`, `tools::permission`, `cli::{provider, vision}` | ① 位置车道识别（`acp` 位于首个位置参数，`flag.Parse` 在此终止，屏蔽 TTY 向导/PATH 提示/TUI/自动 cron tick）；② 凭据与模型优先级 `flag > SEEK_ACP_PROVIDER/MODEL > auto`；③ 权限与守卫：默认 `PrefDeny`，`SEEK_ACP_YOLO=1` 升为 `PrefYolo` 且在主 `bash` 工具与子代理执行器同时挂载 `IsRemoteMutating` 守卫（阻断 `git push`/远端修改/`gh pr|repo|release|api`）；④ `acpModelMenu` 基于当前车道与 `opencatalog` 行生成 `configId="model"` 下拉选项（值格式 `<provider>:<model>`），`set_config_option` 仅接受已宣告选项并调用 `Agent::set_lane`；⑤ `Prompt` 事件映射为 ACP `session/update`（`agent_message_chunk`、`agent_thought_chunk`、`tool_call`、`tool_call_update`），图片 `ContentBlock`（`image/png|jpeg|webp|gif` base64）走 `vision` 路由，文本中的文件引用走 `fileroute`；⑥ `SEEK_ACP_LOG=<path>` 开启 `<< `/`>> ` 原始协议 trace（写失败吞错不扰流） |

**批 B 独立验收判据**：
- `arbitrate-surfaces::acp` 单元测试覆盖 5 个 ACP 方法、在途 `prompt` 拦截 `set_config_option`、`session/cancel` 中断、布尔 `set_config_option` 拒 `-32602`、未知方法 `-32601`、双锚定成功/非法目录报错、`SEEK_ACP_*` 环境变量真值表。
- `tests/cli_acp.rs` 驱动真实 `arbitrate acp` 二进制经 mock provider 验证：`initialize` → `session/new`（非启动目录 `cwd` 断言双锚定，文件读取与 git 查询均落在目标目录）→ `session/prompt`（文本 + base64 图片 + 工具调用 + thinking chunk）→ `session/set_config_option` 切换模型 → `SEEK_ACP_YOLO=1` 允许本地命令但 `git push` / `gh pr create` 被 `IsRemoteMutating` 阻断 → `SEEK_ACP_LOG` trace 文件记录完整帧且不污染 stdout。

---

### M5.3 批 C：运维双入口 `-dream` / `-dream-write` 与 `-benchmark`（Plan 4 · 并行泳道 3）

> **并行属性**：完成 M5.0 后即可启动（甚至完全不依赖 `arbitrate-surfaces` 任何代码），**不依赖 M4 Plan 4–6**，可与 Plan 2、Plan 3、Plan 5、Plan 6 **完全并行**。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/memory/dream.go` | 316 | 288 | `arbitrate-agent::dream` | 跨项目用户特质（L 层）思考提炼编排 | `state::{memory, soul}`, `agent::distill::ChatClient`, `core::types` | **保持 `arbitrate-state` 无网络/无 provider 边界（`D02`）**：复用 `arbitrate-state::soul::{Soul, LCandidate, merge_into_l, evaluate_pending}`；在 `arbitrate-agent::dream` 实现 `DreamInput` / `DreamProject` / `DreamSession`、`DREAM_SYSTEM_PROMPT`（品牌最小适配为 `arbitrate`，保留「项目事实 vs 用户特质」核心判据与 `≥2` 跨项目来源约束）、`build_dream_user_message`（人类可读摘要，UTF-8 安全截断）、`Dreamer::dream`（经思考模式 `ChatClient` 调用，剥离围栏 JSON 解析、强制执行 **N ≥ 2 不同项目来源** 后置过滤，剔除单项目来源候选，空数组合法返回）、`format_l_candidates_markdown` |
| `cmd/seek/dream.go` | 154 | —（补 Rust 集成测试） | `src/cli/dream.rs` + `src/cli/mod.rs` | `-dream` / `-dream-write` CLI 入口与审阅写入闭环 | `agent::dream`, `state::{memory, session, soul}` | ① 需要 DeepSeek 思考客户端（非 DeepSeek 车道清晰报错退出）；② 扫描 `~/.arbitrate/projects/` 全部非空项目活跃记忆（全空或无项目提示 stderr 正常返回 0）+ best-effort 收集最近最多 30 个会话 × 每会话末尾 10 条消息（单会话失败静默跳过）；③ 3 分钟单次思考超时；④ **默认 `-dream` 仅预览**（打印 Markdown 候选列表 + 提示 `-dream-write`），不修改 `~/.arbitrate/soul.md`；⑤ `-dream-write` 加载 `Soul` → `merge_into_l`（Jaccard ≥ 0.55 / CJK 相似度去重）→ `evaluate_pending`（来源 ≥ 3 且满 14 天晋升 Stable，超 30 天过期清理）→ `apply_maintenance` 原子写盘并遵守 ~450/500 token 预算；⑥ `-dream-write` 单独传入且未设 `-dream` 的边界行为与提示明确测试 |
| `cmd/seek/benchmark.go` | 308 | 274 | `src/cli/benchmark.rs` + `src/cli/mod.rs` | `-benchmark <self-hosting\|fim-patch>` 与 `-benchmark-out` 自举评测入口 | `agent`, `state::session`, `core::{cache, pricing}` | ① 预设任务表 `self-hosting`（`fim_min_calls = 0`）与 `fim-patch`（`fim_min_calls = 1`），未知任务名清晰列出可选预设并非零退出；② **按零 Go 约束适配任务提示词面向 Rust / Cargo**：`self-hosting` 读写本仓库 Rust 文件（如 `crates/arbitrate-core/src/cache.rs`）并运行 `cargo test -p arbitrate-core --locked` 后 `git checkout -- ...` 还原；`fim-patch` 经 `fim_complete` 对 Rust 文件做小补丁并运行 `cargo check --locked` 后还原；③ 强制提升策略至 `PrefYolo`；④ 消费 `Agent` 事件流统计 `turns`、`elapsed`/`elapsed_sec`、`total_tool_calls`、`fim_calls`、`fim_usage_ratio`、累计 token、`cache_hit_ratio`、`cache_hit_after_turn_5`（第 6 轮起增量命中率）、锁定成本与 `errors`；每 `TurnEnd` 同步保存进度；⑤ 阈值判定：`cache_hit_ratio >= 0.60` 且 `fim_calls >= task.fim_min_calls` 且 `errors.is_empty()`；⑥ 人类可读摘要输出 stderr，结构化 JSON 报告输出 stdout 或 `-benchmark-out <file>`；未达标仍先写出完整 JSON 报告再返回非零错误 |

**批 C 独立验收判据**：
- `arbitrate-agent::dream` 单元测试覆盖 N≥2 跨项目过滤（单项目丢弃、重复项目去重、2+ 项目保留）、围栏 JSON 解析、空结果、Markdown 格式化与 `Soul` 合并晋升往返。
- `tests/cli_dream.rs` 用 mock DeepSeek provider 验证 `-dream` 预览零写盘、`-dream-write` 写入 Pending + 晋升 Stable + 重启重读、无项目/空项目优雅退出。
- `tests/cli_benchmark.rs` 用 mock provider 验证 `self-hosting`（达标 pass 与缓存不足 fail）、`fim-patch`（FIM 调用 0 次 fail 与 ≥1 次 pass）、turn 6+ 增量命中率计算、`-benchmark-out` 写文件与未知任务名报错。

---

### M5.4 批 D：远程控制面 `controlplane`（Plan 5 + Plan 6）

> **拆分为 Plan 5（Wave 1 并行泳道 4：核心控制面引擎）与 Plan 6（Wave 2 并行泳道 5：WebFrontend 全套实现）**，降低单 PR 体量并允许核心引擎与 RPC/ACP/Dream 并行推进。

#### D1. Controlplane 核心引擎（Plan 5 · Wave 1 并行泳道 4）

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/controlplane/frontend.go` + `fake/fake.go` | 206 | 167 | `arbitrate-surfaces::controlplane::{frontend, fake}` | `Frontend` / `StreamSender` 端口、`ConvID`、测试用 `FakeFrontend` | `std`, `tokio` | `ConvID`（`<frontend>:<native>`，按首个 `:` 拆分，native 可含 `:`，缺任一侧无效）；`Inbound { conv, text, sender, event_id, direct_at }`；`Reply { text }`；`RunEvent`（映射子进程 NDJSON 行）；`Frontend`（`name`/`run`/`send`）与可选 `StreamSender`（`send_stream`）解耦；`FakeFrontend` 供 `--frontend=fake` 与全链路测试 |
| `internal/controlplane/bindings.go` | 260 | 419 | `arbitrate-surfaces::controlplane::bindings` | 会话→项目绑定持久化存储 | `core::paths`, `state::atomic` | 存储路径 `~/.arbitrate/serve/bindings.json`（测试可注入路径）；**Rust 自有 `schema_version = 1` + `i64` UTC**；进程内互斥锁 + 原子写（`tmp + sync + rename`，0600/0700）；支持 `get`/`list`/`put`/`delete`；缺失文件视为空表，未知 `schema_version` 或损坏 JSON 显式报错（`D09`），不静默覆写丢绑定 |
| `internal/controlplane/executor.go` + `executor_{unix,windows}.go` | 631 | 1,159 | `arbitrate-surfaces::controlplane::executor` | `arbitrate` 子进程调度器、流式解析、单次自愈与跨平台进程树清理 | `tokio::process`, `serde_json` | 调用 `<arbitrate_bin> -p <msg> --json --no-cron-tick [-resume <sid>] [--yolo]`（`stdin = null`，`cwd = req.dir`，无 shell）；① 双层并发控制：每 `ConvID` 串行门控（支持 cancel 等待）+ 全局信号量（默认 `max_parallel = 2`，受 `serve.max_concurrency` 覆盖）；② 逐行流式读取 stdout NDJSON 折叠 `seekOutcome` 并实时回调 `emit(RunEvent)`；③ **单次自愈重试**：当带 `-resume` 失败且判定可重试（如损坏/失效会话）时自动去掉 `-resume` 作为首轮重跑一次并标记 `context_reset = true`，二进制缺失/非法目录等确定性失败不重试；④ 超时/取消（`/cancel`）时按平台杀整棵进程树（Unix 独立进程组 `killpg(SIGKILL)`；Windows Job Object 终止，复用 M2 `bgjob` 经验），回收子进程后归还槽位 |
| `internal/controlplane/router.go` | 522 | 828 | `arbitrate-surfaces::controlplane::router` | 控制面路由大脑：去重、触发过滤、指令解析与执行调度 | `controlplane::{frontend, bindings, executor}` | 严格按序处理每条 `Inbound`：① `EventID` 环形去重（默认容量 1024，空 ID 不去重）；② 非 `DirectAt` 忽略；③ 斜杠指令解析（跨前端一致）：`/bind <path>`（校验目录存在，写绑定并重置 session）、`/projects`（列出配置候选项目与当前绑定）、`/switch <path>`（切换项目并重置 session）、`/new`（保持项目不变、清空 session）、`/cancel`（取消该 conv 在途执行）；④ 普通消息查询绑定（未绑定回复 `unboundHint` 引导 `/bind`），调用 `Executor::run_stream`（若来源前端支持 `StreamSender` 则透传事件流），成功后写回最新 `session_id` 并按 `ConvID` 前缀回投对应前端 `send` |
| `internal/controlplane/serve.go` | 305 | 464 | `arbitrate-surfaces::controlplane::serve` | 多前端扇入、三阶段优雅排空与 `ExitCode` 0/1/2 契约 | `tokio` | 校验前端列表非空且 `name()` 无重复（冲突拒绝防串台）；并发启动全部前端扇入统一队列；收到 `ctx` 取消或全部前端异常退出后执行**三阶段停机**：① 取消前端入站；② `drain`（默认 `DrainWait = 10s`）继续派发队列残余直至全部 `run` 退出或超时（超时置 `ErrDrainIncomplete`）；③ `settle`（`HandlerGrace = 5s`）等待在途 handler 收尾，超时取消 handler `ctx` 再给一次 `HandlerGrace`；**退出码单一权威 `exit_code(err)`**：`Ok` → `0`，含 `ErrDrainIncomplete`（含与 `ErrFrontendsDown` 叠加）→ `1`，`ErrNoFrontends` / `ErrFrontendsDown` / 配置错误 → `2` |

**批 D1（Plan 5）独立验收判据**：
- `controlplane` 核心单元测试覆盖：`ConvID` 编解码与坏值、`BindingStore` 原子写/重启读取/损坏报错、`Executor` 同 conv 串行 + 跨 conv 并发上限 + `-resume` 失败自愈重跑 + `/cancel` 与超时跨平台进程树清理、`Router` 5 条指令 + LRU 去重 + 未绑定提示 + 会话 ID 回写、`Serve` 三阶段排空与 `ExitCode` 0/1/2 全组合（含 `ErrDrainIncomplete + ErrFrontendsDown` 归 1）。

---

#### D2. `WebFrontend` 全量实现（Plan 6 · Wave 2 并行泳道 5）

> **并行属性**：依赖 **Plan 2**（资产面 12 项 `rpc::methods`）与 **Plan 5**（`controlplane` 核心），独占 `webfrontend*.rs`；可与 Plan 7 的 `Speaker` / `feishu` 并行。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/controlplane/webfrontend.go` + `webfrontend_conv.go` | 680 | 1,078 | `arbitrate-surfaces::controlplane::web` | HTTP 路由装配、地址门控、`web.token`、会话身份解析与基础端点 | `hyper`, `state::atomic`, `core::paths` | ① `check_web_addr` 硬门控仅允许 loopback（`127/8`、`::1`、`localhost`）与 CGNAT `100.64.0.0/10`，拒绝 `0.0.0.0`/`::`/空主机/LAN/公网 IP/普通域名（默认 `127.0.0.1:8790`）；② `ensure_token` 读取或原子生成 48-hex `web.token`（0600），启动横幅写 `banner`（`web: up: http://<addr>/?token=<tok>`）；③ `conv_from_request` 从 `X-Seek-Conversation`（或 `/events` 的 `?conv=`）校验 `^[A-Za-z0-9._-]{1,64}$`，缺省兼容 `web:default`，非法返 400；④ `GET /`（合法 `?token=` → 写 HttpOnly `seek_web_token` Cookie + 303 重定向 `/`；否则返回嵌入的 `assets/webfrontend.html`）、`GET /state`（返 `{bound, project, session}`）、`POST /msg`（64 KiB 上限，校验 `auth` + Cookie 走 `write_gate`，投递 `Inbound{direct_at: true}` 返 202 `{ok: true}`） |
| `internal/controlplane/webfrontend_auth.go` | 172 | 284 | `arbitrate-surfaces::controlplane::web_auth` | 三形态恒定时间鉴权、CSRF 写闸与 DNS-rebinding `Host` 白名单 | `subtle`, `http` | ① `gate_host` 包裹最外层：仅放行 `localhost`、`127/8`、`::1` 与 `100.64.0.0/10`（含带端口形态），拒绝一切伪造 `Host`（403）；② `auth_kind` 优先级 `?token=` > `Authorization: Bearer` > `seek_web_token` Cookie，任一显式携带但校验失败即拒绝不降级，全分支恒定时间比较；③ `write_gate`：Cookie 鉴权的写请求必须具备同源 `Origin` 或恒定时间匹配的 `X-Seek-Token`（`?token=` / `Bearer` 自身即防 CSRF）；④ Cookie 属性：`Path=/; HttpOnly; SameSite=Lax`（TLS 时附加 `Secure`） |
| `internal/controlplane/webfrontend_static.go` | 194 | 235 | `arbitrate-surfaces::controlplane::web_static` | 启动期 CSP hash 钉死与运行时 gzip 中间件 | `sha2`, `base64`, `flate2` | 启动时从嵌入的 `assets/webfrontend.html` 提取内联 `<script>` 与 `<style>` 计算 SHA-256 hash 构造 `Content-Security-Policy` 响应头（封堵注入脚本与 `eval`）；`with_gzip` 按 `Accept-Encoding: gzip` 压缩 HTML/JSON 等文本响应，**显式旁路 `/events`（`text/event-stream`）保证 SSE 零缓冲** |
| `internal/controlplane/webfrontend_stream.go` | 210 | 553 | `arbitrate-surfaces::controlplane::web_stream` | `StreamSender` 实现、SSE 帧扇出与服务端实时计费 | `core::pricing`, `controlplane::web` | 实现 `StreamSender::send_stream`：为每 conv 维护活跃 `webRun{id, model, session_id}`；将子进程 `RunEvent` 折叠并扇出到该 conv 的全部 SSE 订阅者（16 帧缓冲满则丢弃、不阻塞 executor）：`text_delta`（跳过 reasoning）→ `event: delta` `{run, text}`；`tool_start`/`tool_end` → `event: tool` `{run, id, name, phase, ok?}`（不下发 args/result）；`turn_end` → `event: usage` `{run, prompt, completion, cache_hit, cost_usd}`（服务端调用 `core::pricing` 计价）；`Send` 弹出活跃 `webRun` 并发送默认事件 `{conv, text, run?, session_id?}`；SSE 头 `Content-Type: text/event-stream` / `Cache-Control: no-cache` / `X-Accel-Buffering: no`，首帧 `retry: 3000\n\n`，15s `: ping\n\n` 心跳 |
| `internal/controlplane/webfrontend_rpc.go` | 93 | 449 | `arbitrate-surfaces::controlplane::web_rpc` | `POST /rpc` 资产面端点托管 | `surfaces::rpc` | 需通过 `auth`；仅允许 `POST`（否则 405）；请求体上限 `1 MiB`（超限 413）；单调用模式（数组批量返 HTTP 200 + JSON-RPC `-32600`）；解析/信封/分发错误一律 HTTP 200 返回 JSON-RPC 错误信封，通知返 `204 No Content`；`NewWeb` 初始空 `Registry`（全部返 `-32601`），由 `servecli` 装配阶段挂载 5 族 12 项只读方法 |
| `internal/controlplane/webfrontend_subagents.go` + `webfrontend_topic.go` | 293 | 852 | `arbitrate-surfaces::controlplane::{web_subagents, web_topic}` | `GET /subagents` 列表/详情与 `/events?topic=subagents` 增量推送 | `state::subagents`（M4 Plan 3 已交付） | ① `GET /subagents`（需 `auth` + 已绑定 conv，未绑定返 400）：列表模式 `?parent=<sid>` 调用 `SubagentStore::list_project` 返回折叠数组；详情模式 `?sub=<sub-sid>`（优先于 `parent`）返回 `{sub, last_assistant}`（缺失返 404）；② `/events?conv=...&topic=subagents`：校验 topic 仅允许 `"subagents"` 且 conv 已绑定（非法或未绑定在写 SSE 头前返 400 JSON）；按 `index_path` 共享单一 `subagents::Follower` 轮询任务（订阅数即引用计数，末订阅断开自动退出，结构性杜绝跨项目串推）；客户端 topic 通道容量 256 采用 **drop-oldest** 淘汰策略，推送 `event: subagents` `{topic, event, sub}` |

**批 D2（Plan 6）独立验收判据**：
- 全套 HTTP/SSE/RPC 集成测试逐条覆盖本文 §3.1 冻结前端契约清单：
  - 地址绑定：`127.0.0.1:0`/`[::1]:0`/`100.64.x.y` 通过检验，`0.0.0.0:8790`/`[::]:8790`/`192.168.1.10:8790`/`example.com:8790` 被拒；
  - 认证与安全：`/?token=` 303 换 Cookie 与 URL 清洗、三形态鉴权优先级与失败不降级、Cookie 写面无 `Origin`/`X-Seek-Token` 403、伪造 `Host` 403、CSP 头携带与嵌入 HTML 匹配的 SHA-256 hash、HTML gzip 压缩而 SSE 未压缩；
  - 聊天与流式：两 conv 间 SSE 严格隔离、`/bind`/`/projects`/`/switch`/`/new`/`/cancel` 经 `POST /msg` 透传、`delta`/`tool`/`usage` 与带 `run`/`session_id` 的最终 `reply` 顺序与字段匹配前端 `assets/webfrontend.html`；
  - 资产面与任务面板：`POST /rpc` 全 12 项方法与错误码、`GET /subagents` 列表/`?sub=` 详情、`/events?topic=subagents` 先订阅后写入 `subagents.jsonl` 实时收到推送且跨项目零泄漏、满缓冲 drop-oldest。

---

### M5.5 批 E：语音前端 `VoiceFrontend` + `Speaker` TTS + `feishu` 特性门控 + `servecli` 装配（Plan 7 · Wave 2 并行泳道 6）

> **并行属性**：本计划内 `Speaker`（TTS）与 `feishu` 特性门控模块**不依赖 Plan 6，可与 Plan 6 并行开发**；`VoiceFrontend::attach(web)` 与 `servecli` 装配在 Plan 6 合入后完成接线。

| 参考包 / 文件 | 源码行 | 测试行 | 目标 Rust 模块 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|---|
| `internal/controlplane/voicefrontend.go` | 352 | 513 | `arbitrate-surfaces::controlplane::voice` | 按住说话入站语音前端（`--frontend=voice`） | `deepseek::asr`, `controlplane::web` | 定义 `VoiceAsr` trait + `DeepSeekVoiceAsr` 实现（复用 M1 `arbitrate-deepseek::asr`）；无独立监听端口，须通过 `attach(&mut WebFrontend)` 在 `run` 前挂载 `POST /voice`（受同款 `auth` + `write_gate` 保护）；校验体大小 ≤ `8 MiB`（超限返 413）、魔数嗅探合法音频（WAV/OGG/WEBM 等）、读取 `X-Seek-Conversation`（回显目标 web conv）、`X-Seek-Device`（构造独立绑定会话 `voice:<device>`，上限 1024 设备追踪防内存膨胀）与 `X-Seek-Voice-Event`（作 `Inbound.event_id` 去重）；队列深度 4 异步调用 ASR，成功在 web conv SSE 推 `event: voice` `{text}` 并向 router 投递 `Inbound`，失败推 `event: voice-error` `{error}`；`send` 将回复透传回对应 web conv 的 SSE |
| `internal/controlplane/speaker.go` | 386 | 481 | `arbitrate-surfaces::controlplane::speaker` | 出站语音合成与播报（TTS + 限流 + 本地播放器） | `deepseek::tts`, `core::paths` | 定义 `VoiceTts` trait + `DeepSeekVoiceTts`（复用 M1 `arbitrate-deepseek::tts`）与可注入 `Player` 闭包（生产按平台调用 `afplay`/`aplay`/`paplay`/PowerShell，测试用替身）；每 conv 每分钟限流默认 3 次（`ErrSpeakThrottled`，维护上限 4096 conv 映射防泄漏）；临时 WAV 文件安全命名写盘播放并清理；记录 `~/.arbitrate/serve/voice-usage.jsonl`（Rust `schema_version = 1` + `i64` UTC）；暴露 `speak_notification(event, title, body)` 适配 M4 `routines` 的 `SpeakerDispatcher` 回调槽 |
| `internal/controlplane/feishu/{doc,frontend}.go` + `buildtags_test.go` | 103 | 179 | `arbitrate-surfaces::controlplane::feishu`（`#[cfg(feature = "feishu")]`） | 外部聊天渠道特性隔离占位与构建门禁 | `controlplane::frontend` | 镜像上游 D-F1：`feishu` 占位前端仅在启用 `--features feishu` 时编译并注册，默认构建零飞书/外部 IM SDK 依赖；测试同时覆盖默认构建排除验证（`tests/dependency_graph.rs`）与 `--features feishu` 扇入验证 |
| `internal/servecli/servecli.go` + `docs/serve/*` + `deploy/seek-serve.plist` + `scripts/install-serve.sh` | 343 | 1,000 | `src/cli/subcommands/serve.rs` + `deploy/arbitrate-serve.plist` + `docs/serve/` + `scripts/install-serve.sh` | `arbitrate serve` 子命令装配、信号排空与服务部署样例 | `surfaces::controlplane`, `surfaces::rpc`, `core::config` | 严格对齐 [CLI 源码审计](../cli-source-audit.md) J13：① 前置 help 扫描（`help` 首位、`-h`/`--help` 在 `--` 前任意位置 → stdout + `exit 0`）；② 支持可重复 `--frontend`（注册 `fake`/`web`/`voice`）与 `--listen`（覆盖 `serve.web_addr`，不修改原 `Config`）；③ 空 `--frontend`、未知前端、`--frontend=voice` 缺 `--frontend=web`、非法 `--listen` 均打 stderr 并包装 `ErrNoFrontends` 走 `exit 2`；④ 为 `web` 挂载 5 族 12 项只读 RPC 方法、为 `voice` 调用 `attach(web)`；⑤ 监听 `SIGINT`/`SIGTERM` 触发三阶段优雅排空，按 `controlplane::exit_code` 返回 `0`/`1`/`2` 且 `main` 不重复打印错误；⑥ 适配 `deploy/arbitrate-serve.plist`、`docs/serve/arbitrate-serve.{plist,service}`、`scripts/install-serve.sh`（默认 `~/.local/bin/arbitrate`、强杀超时 30s > `10s + 2×5s`） |

**批 E（Plan 7）独立验收判据**：
- `VoiceFrontend` 测试覆盖：`POST /voice` 正常转写回显 `voice` 事件 + 路由至 `voice:<device>`、超 8 MiB 返 413、坏音频/ASR 失败推 `voice-error`、重复 `X-Seek-Voice-Event` 去重、Cookie 写面 CSRF 校验。
- `Speaker` 测试覆盖：限流（第 4 次/分钟返 `ErrSpeakThrottled`）、替身 `Player` 播放与临时文件清理、`voice-usage.jsonl` 持久化与 `speak_notification` 行为。
- `tests/cli_serve.rs` 覆盖 `serve` 无参 exit 2、`--frontend=voice` 缺 `web` exit 2、非法 `--listen 0.0.0.0:8790` exit 2、`--frontend=web -h` stdout/0、真实 web+fake 烟测（`GET /` 200 HTML → 无 token `POST /msg` 401 → 鉴权 `POST /msg` → SSE 收 `unboundHint` → 信号排空退出 0）。
- `cargo test --locked -p arbitrate-surfaces --features feishu` 验证特性隔离前端扇入，默认构建由 `tests/dependency_graph.rs` 证明零 `feishu` 泄漏。

---

### M5.6 阶段验收（Plan 8 · Wave 3 串行收口）

- [ ] **全部 M5 Stub 清零与 CLI 契约全绿**：`src/cli/mod.rs` 移除 `keys`、`serve`、`-rpc`、`acp`、`-dream`、`-benchmark` 全部 stub；`tests/cli_contract.rs` 针对 45 规范命令 / 32 顶层 flag / 12 预分发动词 / 3 位置车道（含 `keys` exit 2、`serve` 0/1/2、`acp` 位置终止）全部通过。
- [ ] **五入口闭环验证**：以 Rust mock provider 与自有 Rust 创建的数据端到端验证 CLI（headless）、TUI、`arbitrate serve --frontend=web --frontend=voice`、`arbitrate acp`、`arbitrate -rpc` 五入口驱动同一 Agent/Session/Memory/Subagent 体系；确认零 `~/.seek`/`.seek` 回退读取（预置诱饵目录不被读取或修改）。
- [ ] **冻结 `assets/webfrontend.html` 契约零回归**：`tests/assets.rs` 校验冻结 HTML/LICENSE/NOTICE 字节零变化；Rust HTTP/SSE/RPC 集成测试逐条通过 §3.1 全部端点、安全头、Cookie/CSRF、SSE 事件、`POST /rpc` 12 方法与 `/subagents` 任务面板断言。
- [ ] **ACP 无人值守安全红线**：`tests/cli_acp.rs` 验证非启动目录 `cwd` 双锚定、`SEEK_ACP_YOLO=1` 放行本地操作同时 `IsRemoteMutating` 阻断 `git push`/`gh pr` 等远端变更、`session/set_config_option` 在途拒切与轮间切换成功。
- [ ] **Dream & Benchmark 离线验收**：`tests/cli_dream.rs` 验证 `-dream` 预览只读与 `-dream-write` N≥2 过滤/合并/晋升/token 预算；`tests/cli_benchmark.rs` 验证 Rust/Cargo 预设任务指标计算、阈值判定与 JSON 报告输出。
- [ ] **依赖图、特性隔离与三平台原生 CI**：`tests/dependency_graph.rs`（默认与 `--all-features`、`surfaces` ↔ `tui` 无交叉、默认构建无 `feishu`）、`cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo test --workspace --locked`、Linux `cargo deny` 与 `x86_64-unknown-linux-musl` 纯静态 ELF（无 `PT_INTERP` / `DT_NEEDED`）三平台全绿。
- [ ] **必需手工验收清单（单列登记，不混入自动化宣称）**：
  - 浏览器手测 `arbitrate serve --frontend=web`（含 `/?token=` 换票跳 `/`、聊天流式与工具折叠、快捷指令 `/bind`/`/projects`/`/switch`/`/new`/`/cancel`、会话分页浏览器、记忆浏览器、统计视图、后台子代理实时面板、localhost 麦克风按住说话 `--frontend=voice`）；
  - Zed（或兼容 ACP 客户端）连接 `arbitrate acp` 手测握手、多轮对话、图片粘贴、模型切换与取消。

---

## 3. 接口契约（冻结前端契约清单 + 跨 Crate 暴露面）

### 3.1 冻结 `assets/webfrontend.html` 客户端契约清单（静态提取自当前仓内冻结原件）

> 以下契约直接逐行提取自 [assets/webfrontend.html](../../assets/webfrontend.html)（1,267 行），Rust `controlplane::web` 与 `rpc::methods` 必须严格满足此 wire 形状；冻结页面字节本身不做修改。

#### A. 通用传输、鉴权与安全头

| 维度 | 客户端发送 / 期望契约 | 服务端实现要求 |
|---|---|---|
| 凭证形态 | ① URL Query `?token=<tok>`（首跳与未换票兜底）；② Cookie `seek_web_token`（首跳 303 写入，后续 `fetch`/`EventSource` 同源自动携带）；③ `Authorization: Bearer <tok>`（脚本面） | 优先级 `?token=` > `Bearer` > Cookie；显式无效不降级；全分支 `subtle` 恒定时间比较；未鉴权一律 `401` JSON `{"error": ...}` |
| 首跳换票 | `GET /?token=<valid>` | `Set-Cookie: seek_web_token=<tok>; Path=/; HttpOnly; SameSite=Lax` + `303 See Other` → `Location: /`（清洗 URL） |
| 写面 CSRF 闸 | 浏览器 `POST /msg`、`POST /voice` 走 Cookie 时自动带 `Origin`；非浏览器客户端可带 `X-Seek-Token` | Cookie 鉴权写请求必须通过同源 `Origin` 或恒定时间 `X-Seek-Token` 校验，否则 `403` |
| 会话身份 | `X-Seek-Conversation: <uuid>`（`fetch`）或 `?conv=<uuid>`（`EventSource`），正则 `^[A-Za-z0-9._-]{1,64}$`；缺省回退 `web:default` | 非法 conv 返 `400`；按 `ConvID("web", native)` 严格隔离绑定与 SSE 订阅 |
| 安全与压缩头 | 整页内联 `<script>`/`<style>`，零外部 CDN；SSE 不可被缓冲或压缩 | `Host` 白名单（loopback + CGNAT，否则 `403`）；CSP 携带内联块 SHA-256 hash；`gzip` 仅压缩文本，旁路 `/events` |

#### B. HTTP 端点清单（7 条）

| 方法与路径 | 查询 / 头 / 请求体 | 状态码与响应 JSON / 流契约 |
|---|---|---|
| `GET /` | 可选 `?token=<tok>` | 合法 `?token=` → `303 /` + `Set-Cookie`；否则 `200 text/html; charset=utf-8` 嵌入 `assets/webfrontend.html`；非 `/` 路径 `404` |
| `GET /state` | 需鉴权 + `X-Seek-Conversation` | `200` `{"bound": bool, "project": string, "session": string}`（未绑定时 `bound: false`） |
| `POST /msg` | 需鉴权 + Cookie 过 `write_gate` + `X-Seek-Conversation`；JSON `{"text": string}`（≤ 64 KiB） | `202` `{"ok": true}`；支持普通文本与 `/bind`/`/projects`/`/switch`/`/new`/`/cancel` 透传 |
| `GET /events` | 需鉴权 + `?conv=<id>` + 可选 `?topic=subagents` | 非法 topic 或 topic 模式下 conv 未绑定 → `400` JSON；成功 → `200 text/event-stream`（`Cache-Control: no-cache`, `X-Accel-Buffering: no`, 首帧 `retry: 3000\n\n`, 15s `: ping\n\n`） |
| `POST /rpc` | 需鉴权；`Content-Type: application/json`；单条 JSON-RPC 2.0 对象（≤ 1 MiB） | 非 POST `405`；超 1 MiB `413`；notification `204`；其余（含解析/方法/业务错）`200` 标准 JSON-RPC 2.0 响应 |
| `GET /subagents` | 需鉴权 + `X-Seek-Conversation`（必须已绑定项目，否则 `400`）；可选 `?parent=<sid>` 或 `?sub=<sub_sid>`（`sub` 优先） | 列表模式：`200` `Subagent[]`（字段：`sub_sid`, `parent_sid`, `type`, `description`, `status` ∈ `active\|completed\|failed\|killed\|orphaned\|promoted`, `background`, `notified`, `started_at` RFC3339, `tokens: {prompt, completion, cache_hit}`）；详情模式：`200` `{"sub": Subagent, "last_assistant": string}`（缺失 `404`） |
| `POST /voice` | 仅 `--frontend=voice` 挂载；需鉴权 + `write_gate` + `X-Seek-Conversation` + `X-Seek-Device` + `X-Seek-Voice-Event`；`audio/wav`（≤ 8 MiB） | 超限 `413`；合法入队 `202`；结果经对应 web conv 的 SSE 命名事件 `voice` / `voice-error` 及回复返回 |

#### C. SSE 事件族清单（`GET /events`）

| SSE `event:` 名 | 触发源 | `data:` JSON 契约 | 消费行为（冻结前端） |
|---|---|---|---|
| （默认无 `event:`） | `WebFrontend::send` | `{"conv": string, "text": string, "run"?: string, "session_id"?: string}` | 有 `run` 时整泡替换为权威终文并关流式态；有 `session_id` 时更新顶栏短 sid；刷新 `/state` |
| `delta` | `SendStream(text_delta)`（跳过 reasoning） | `{"run": string, "text": string}` | 按 `run` 聚合进当前文本块，rAF 合帧渲染 |
| `tool` | `SendStream(tool_start \| tool_end)` | `{"run": string, "id": string, "name": string, "phase": "start"\|"end", "ok"?: bool}` | 按 `id` 幂等渲染单行状态（`⚙`/`✔`/`✘`），不传 args/result |
| `usage` | `SendStream(turn_end)` | `{"run": string, "prompt": int, "completion": int, "cache_hit": int, "cost_usd": float}` | 顶栏累加 tokens 与服务端计价 `cost_usd` |
| `subagents` | `?topic=subagents` 共享 `Follower` | `{"topic": "subagents", "event": string, "sub": Subagent}` | 按 `sub_sid` 合并列表，若详情打开同 `sub_sid` 则拉刷新 |
| `voice` | `VoiceFrontend` ASR 成功 | `{"text": string}` | 在聊天流回显用户语音转写气泡（`you`） |
| `voice-error` | `VoiceFrontend` ASR 失败 | `{"error": string}` | 在聊天流显示灰色提示气泡（`hint`） |

#### D. `POST /rpc` 页面直接消费方法与完整注册方法集

| 方法名 | 前端调用点 | 请求 `params` | 响应 `result` 核心字段（前端依赖） |
|---|---|---|---|
| `session/list` | 会话浏览器 / 统计选择器 | `{}` | `{sessions: [{sid, title, last_at, turns, model}]}` |
| `session/get` | 会话详情元信息行 | `{sid}` | `{header: {model, cwd, ...}, turns, cumulative_usage: {prompt_tokens, completion_tokens, ...}}` |
| `session/messages` | 会话消息分页（50/页） | `{sid, limit, cursor?}` | `{messages: [{role, content, tool_calls?, tool_call_id?}], next_cursor?}` |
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
| `arbitrate-surfaces::controlplane` | `Frontend`/`StreamSender`、`ConvID`、`BindingStore`、`Executor`、`Router`、`Serve`/`exit_code`、`WebFrontend`、`VoiceFrontend`、`Speaker`、`FakeFrontend`、`#[cfg(feature = "feishu")] feishu` | `Executor` 跨平台进程树清理与单次自愈；`WebFrontend` 完整满足 §3.1 契约；`Speaker::speak_notification` 对接 M4 `SpeakerDispatcher` |
| `arbitrate-agent::dream` | `Dreamer`、`DreamInput`、`build_dream_user_message`、`format_l_candidates_markdown` | 复用 `arbitrate-state::soul` 与 `distill::ChatClient`，保持 `state` 零网络依赖 |
| `arbitrate`（bin） | `keys` / `serve` 预分发子命令、`acp` 位置车道、`-rpc` / `-dream` / `-dream-write` / `-benchmark` / `-benchmark-out` 顶层入口 | 严格遵守 [CLI 源码审计](../cli-source-audit.md)；M6 直接调用 `arbitrate -benchmark` 与 `arbitrate serve` 做全量验收 |

---

## 4. Rust 技术映射与行为偏差登记

| Go 机制 / 上游做法 | Rust 映射 | 偏差 / 强化说明 |
|---|---|---|
| `net/http` + `http.Flusher` + `compress/gzip` | `hyper` + `hyper-util` + `http` + `http-body-util` + `flate2`（复用 `Cargo.lock` 既有纯 Rust 依赖） | 零新增 C-sys 依赖（`D05`）；显式流式 body 替代 `http.Flusher` 保证 SSE 每帧即时刷出且绕过 gzip |
| `//go:build feishu` + `buildtags_test.go` | Cargo optional feature `feishu` + `tests/dependency_graph.rs` 默认构建排除检查 | 结构等价实现 D-F1 SDK 隔离，保证默认发行二进制零聊天渠道 SDK 依赖 |
| `bindings.json` / `voice-usage.jsonl` 上游 JSON 形状 | Rust 自有 `schema_version = 1` + `i64` Unix 秒（UTC），放 `~/.arbitrate/serve/` | **契约性偏差（`D01`/`D05`）**：不读取 `~/.seek/serve/`；未知版本或损坏显式报错 |
| `stats/cache` 按当前时段费率重算 `cost_usd` | 优先使用 Rust session 持久化的锁定 `cumulative_cost_usd`（无锁定值时回退当前时段估算），并向前端输出同字段名 `cost_usd` | **遵循 `D04` 锁定成本核算**：消除跨时段/换模后 Web 统计卡片费用漂移，同时保持前端零改动 |
| `benchmarkPresets` 读写 Go 文件并执行 `go test` / `go vet` | Rust/Cargo 预设任务：读写 `arbitrate-rs` 内 Rust 文件并执行 `cargo test --locked` / `cargo check --locked` | **遵循零 Go 依赖红线（总纲约束 11）**：自举基准测试彻底面向 Rust 工程，保持相同指标与阈值结构 |
| `servecli` 路径 `~/.seek/serve/` 与 `deploy/seek-serve.plist` | `~/.arbitrate/serve/` 与 `deploy/arbitrate-serve.plist` / `scripts/install-serve.sh`（默认 `arbitrate`） | 品牌与路径按约束 4/10/13 适配；前端 `webfrontend.html`、协议头 `X-Seek-*`、`seek_web_token` 与 `SEEK_*` 环境变量按约束 10/13 原样保留 |
| `acp` `session/new` 同步 `os.Chdir` | `std::env::set_current_dir` + `Policy::reanchor` | 与上游单进程单 ACP 会话模型一致；集成测试通过子进程执行 `arbitrate acp` 隔离进程级 `cwd` 变更，单元测试用独立锁或替身验证 |

---

## 5. 风险与对策（阶段内）

| 风险 | 等级 | 对策 |
|---|---|---|
| **冻结前端 DTO 细微字段/时间格式偏差**（如 Rust 磁盘存 `i64` Unix 秒而前端直接调用 `new Date(s.last_at)` / `new Date(s.started_at)`） | 高 | 所有返回给冻结前端的接口 DTO（`session/list`、`memory/list`、`memory/get`、`GET /subagents`、`/events?topic=subagents`）统一将 `i64` 秒格式化为标准 RFC3339 字符串（纯 `std`），并写专项反序列化与 JS 兼容格式断言 |
| **SSE 缓冲、慢客户端阻塞或断线泄漏 `Follower`** | 高 | `/events` 显式绕过 gzip 并逐帧刷新；conv 通道固定 16 缓冲满即丢、topic 通道固定 256 采用 drop-oldest；`topicFollow` 按引用计数自动停止后台轮询，单元测试验证客户端断连后轮询任务归零 |
| **Web 安全边界漏防**（DNS rebinding、`0.0.0.0` 误绑、Cookie CSRF、弱 Token 比较、CSP 拦截内联脚本） | 高 | 每项安全边界设独立红队单测：`0.0.0.0`/`::`/私网 IP 绑定拒绝、伪造 `Host` 403、Cookie 写面缺 `Origin` 403、错误 `?token=` 不降级到有效 Cookie、启动期从嵌入字节实算 CSP SHA-256 并与 `<script>`/`<style>` 逐块校验 |
| **`Executor` 跨平台子进程泄漏与信号排空死锁** | 中高 | 复用 M2 `bgjob` 已验证的 Unix 进程组 `killpg` 与 Windows Job Object 机制；`Serve` 三阶段超时预算严格受限（测试注入短超时验证 `DrainWait`/`HandlerGrace` 及 `ExitCode` 0/1/2） |
| **与 M4 Plan 4–6 的并行接口漂移**（`IsRemoteMutating`、`SpeakerDispatcher`、`-no-cron-tick`） | 中 | 本文已在 §1 显式列出全部 3 处 M4 缝隙；Plan 2/4/5 完全不依赖 M4 Plan 4–6，Plan 3/7 通过清晰函数/trait 边界隔离并在 M4 合入后一次对接 |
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

## 7. 后续（执行计划拆分、并行开发波次与推进顺序）

M5 按 **8 份子执行计划**（正式开工时落盘于 `docs/superpowers/plans/`）推进；支持按下方 **4 个波次（Wave 0–3）** 并行开发（也可按单线 1 → 2 → 3 → 4 → 5 → 6 → 7 → 8 串行推进）：

```mermaid
flowchart LR
  P1["Plan 1 (M5.0): 前置契约、依赖与骨架"]
  P2["Plan 2 (M5.1): keys + stdio rpc + 12 资产面 RPC"]
  P3["Plan 3 (M5.2): ACP 协议与 arbitrate acp"]
  P4["Plan 4 (M5.3): -dream 与 -benchmark"]
  P5["Plan 5 (M5.4a): controlplane 核心引擎"]
  P6["Plan 6 (M5.4b): WebFrontend 全量"]
  P7["Plan 7 (M5.5): Voice + Speaker + feishu + servecli"]
  P8["Plan 8 (M5.6): 阶段验收与五入口闭环"]

  P1 --> P2
  P1 --> P3
  P1 --> P4
  P1 --> P5
  P2 --> P6
  P5 --> P6
  P5 --> P7
  P6 --> P7
  P2 --> P8
  P3 --> P8
  P4 --> P8
  P6 --> P8
  P7 --> P8
```

| 波次 | 计划 | 前置依赖 | 可并行对象 | 主要文件边界（防冲突切分） | 对 M4 Plan 4–6 的依赖 |
|---|---|---|---|---|---|
| **Wave 0** | **Plan 1（M5.0 前置）** | 当前基线 `2d6aa02`（正式开工取届时 `main`） | 串行先行 | `crates/arbitrate-surfaces/Cargo.toml`、`src/{rpc/mod.rs,controlplane/mod.rs}`、`tests/dependency_graph.rs` | 无（仅记录 3 处待对接缝隙） |
| **Wave 1** | **Plan 2（M5.1 批 A）** | Plan 1 | **可与 Plan 3、4、5 并行** | `crates/arbitrate-surfaces/src/rpc/*`、`src/cli/{rpc.rs,subcommands/keys.rs}`、`tests/cli_{keys,rpc}.rs` | **无** |
| **Wave 1** | **Plan 3（M5.2 批 B）** | Plan 1 | **可与 Plan 2、4、5 并行** | `crates/arbitrate-surfaces/src/acp/*`、`src/cli/acp.rs`、`tests/cli_acp.rs` | 共享 M4 Plan 4 `IsRemoteMutating` 守卫 |
| **Wave 1** | **Plan 4（M5.3 批 C）** | Plan 1（甚至可独立于 M5.0） | **可与 Plan 2、3、5、6、7 全程并行** | `crates/arbitrate-agent/src/dream.rs`、`src/cli/{dream,benchmark}.rs`、`tests/cli_{dream,benchmark}.rs` | **无** |
| **Wave 1** | **Plan 5（M5.4a 批 D1）** | Plan 1 | **可与 Plan 2、3、4 并行** | `crates/arbitrate-surfaces/src/controlplane/{frontend,bindings,executor*,router,serve,fake}.rs` | 仅透传既有 `--no-cron-tick` 标志 |
| **Wave 2** | **Plan 6（M5.4b 批 D2）** | Plan 2 + Plan 5 | **可与 Plan 3、4 及 Plan 7(`Speaker`/`feishu`) 并行** | `crates/arbitrate-surfaces/src/controlplane/web*.rs` | **无**（`subagents::Follower` 已在 M4 Plan 3 完成） |
| **Wave 2** | **Plan 7（M5.5 批 E）** | Plan 5（`Speaker`/`feishu`）；Plan 6（`Voice`/`servecli`） | `Speaker`/`feishu` **可与 Plan 6 并行** | `crates/arbitrate-surfaces/src/controlplane/{voice,speaker,feishu}.rs`、`src/cli/subcommands/serve.rs`、`deploy/`、`docs/serve/`、`scripts/install-serve.sh` | M4 Plan 6 `SpeakerDispatcher` 槽位对接（可选最后一步接线） |
| **Wave 3** | **Plan 8（M5.6 阶段验收）** | Plan 1–7 全部 | 串行收口 | `src/cli/mod.rs`（去 stub）、`tests/m5_acceptance.rs`、`tests/cli_contract.rs`、手测清单 | 全部 M4 Plan 1–6 合入后完成最终收口 |

> **并行集成建议**：采用多 worktree 并行开发 Wave 1 时，建议将 `src/cli/mod.rs` 路由注册与 `crates/arbitrate-surfaces/src/lib.rs` 模块导出保持极简（仅一行 `pub mod ...` 与一分支分发），并在每个子计划合并回集成分支后立即运行 `cargo fmt --check --all && cargo clippy --workspace --locked -- -D warnings && cargo test --workspace --locked -- -q`。
