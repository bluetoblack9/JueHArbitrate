# 上游 Go 源码清理

现有 `reference/upstream/` 归档包含以下三个文件，保留现状。后续开发涉及相应功能时，从锁定的本地 Seek 只读核对行为，用 Rust 自有夹具或生成器覆盖所需功能，并核对归档引用后处理存量文件。禁止将这些文件接入构建、测试、安装或发布流程。[总纲](seek-rust-rewrite-plan.md#重写与评审边界)

- 文档搜索索引生成器 `scripts/gendocssearch/main.go`
- 评测样例 `eval/cases/read-tail-fact/testdata/app.go` 和 `eval/cases/read-whole-file/testdata/server.go`

# 延后登记（计划 1 末）

- core 15 包实现与测试：计划 2（批A）/ 计划 3（批C）/ 计划 4（批B+D）
- 类型化 core 配置/消息样例：随计划 2–4（D12）；场景清单已登记 docs/m2-scenarios.md
- state 重启/resume、distill 基础能力、sysprompt 适配、-install flag 与短路测试：M2
- keymap 集成场景：M2/M3；Windows 交互 PATH 提示：M3
- friction/fileroute：M2；schedule_wakeup/routines：M4
- 冻结前端契约提取与接口适配：M5（开工前置）
- CI 三平台远端结果已签收。验证提交为 `527ec07`，见[计划 4 交付归档](archive/m0-plan4/README.md#三平台原生-ci-签收)
- 旧 Go 文件/记录兼容测试：明确排除（总纲约束 4/11），不移植
- YAML crate 定案：不引入（计划 2 D2-5）——上游 frontmatter 为手写 4 形状解析器，Rust 移植 std-only
- agenttypes load 逐条目目录 IO 错误静默跳过（filter_map(Result::ok)）：计划 2 Task 6 评审 Important 发现，用户裁决按计划接受——上游 Go os.ReadDir 整目录报错，Rust 单条目错误罕见且新分支不可移植测试；需加强启动诊断时改 match 计入 errors

# 延后登记（计划 3 末）

- Message/ChatResponse 等共享领域类型已在 M1.0 交付（`7be0c23`），各 provider 的 wire 编解码由后续批次实现。[M1.0 签收](m1-provider-contract.md#m10-签收)
- opencatalog 刷新安装入口接线：M1（set_model_rates/set_limits 已建 + 合成 id 测试）
- Tracker 生产接线（agent TurnEnd → record/set_base/seal/record_flat_cost）：M2
- 锁定成本持久化接线（M2 保存 cumulative()+cumulative_cost()，resume 经 set_base_locked 恢复；平价成本折叠进总额）：M2（D3-9 契约已建）；token-only 近似路径（set_base）仍丢失平价成本——上游天花板保留
- adopt_child 生产调用方（subagent spawn）：M4
- `tts_billable_chars` 和 `TTS_MAX_BILLABLE_CHARS` 已在 M1.0 交付（`c735b50`），批 D 接入 TTS 请求验证与计费。[M1.0 签收](m1-provider-contract.md#m10-签收)
- TurnRecord 的 model/tier 审计字段：M2 会话导出需要时再加（D3-5）
- core Cargo.toml 尾换行：M1 批（计划 2 遗留 hygiene 组）
- serde_json dev-dep 冗余声明清理：M1 批（计划 3 Task 1 评审 minor，normal deps 已对集成测试可见，dev-dep 条目为功能性 no-op；与尾换行同批 1 行改动）
- seal() extra_cost≠0 且 ≥2 轮时浮点重结合 ~1 ulp 显示漂移：计划 3 终审 minor（brief 逐字上游形状，D3-7 左结合已满足）；该路径变用户可见时补 doc 注释或容差回归测试

# 延后登记（计划 4 末）

[计划 4 交付归档](archive/m0-plan4/README.md)记录 `a6f7b3d` 的任务映射和最终本地验收结果。

- Windows `-install` 接线归 M2，交互 PATH 提示归 M3。M0 已实现平台辅助和可注入后端。UNC host/share 段的 `..` 保护归 M3。PATH 比较目前采用 ASCII 大小写折叠，Unicode 路径的比较规则待 Windows 接线时确认。
- keymap CLI 和 TUI 集成归 M2/M3。M0 解析范围限于单层段与字符串键值，仅加载 `[bindings]`。完整 TOML 语法和非 ASCII 警告引号细节暂不纳入。
- i18n 格式化器忽略多余实参，`%q` 的 Unicode 可打印判定采用 Rust 近似。后续调整语言解析时补 `config_lang` 与 `LC_ALL` 均有效且冲突的用例。
- projectmd 调用方在 M2 接线时传入已解析的工作目录，并明确非常规文件、输入读取上限与截断原字节计数。后续调整查找时补第五个候选可见、第六个不可见的边界用例。
- M2 Plan 5 已为 `edit` 接上 diff 输入限制。原文和候选各限 1 MiB，LCS 矩阵限 1,000,000 单元。pathop 若引入异步工作或变更写入顺序，再给替身增加完整的操作顺序断言。
- 本地验收代码 `b9a7009` 在 Rust 1.90.0 的 macOS 工作区通过 290 项测试，1 项原有生成器测试保持忽略。格式、严格 clippy、Windows GNU 目标含测试的 check 与严格 clippy、Linux musl 目标 check 均通过。此处为本地验收阶段记录，后续原生 CI 结果见交付归档。
- 复评追加的回归使 macOS 工作区测试增至 294 项通过、0 失败、1 项原有忽略。Windows `-install` 接线应处理 `ProcessPathUpdate` 的部分成功状态：注册表若已写入便保留，按请求发出通知，重试可补齐当前进程 PATH。Windows 原生构建和测试已作为 M0.4 签收的一部分通过。

# 延后登记（M1.4 末）

M1（Provider 层）已完成 M1.0–M1.4 全部交付与三平台原生 CI 验收（实现提交 `d9b5066`，详见 [M1.4 交付归档](archive/m1-stage-acceptance/README.md) 与 [M1 Provider 契约与验收](m1-provider-contract.md#m14-阶段验收与签收)）。

## 本阶段已关闭事项

- `opencatalog` 获取、解析、原子磁盘缓存与 `Catalogue` 运行时覆盖表发布 API 已在 M1.3 批 F 交付并验证。
- `tts_billable_chars` 与 `TTS_MAX_BILLABLE_CHARS` 已在 M1.0 交付并在 M1.1 批 D 接入 TTS 请求预检与计费。
- `crates/arbitrate-core/Cargo.toml` 尾换行与冗余 `serde_json` dev-dep 均已核实清理完毕。
- 共享回环测试设施 `tests/support/mock_http.rs` 的 `SseUntilDisconnect` 写端断连竞态与 DeepSeek 工具端点专项超时回归已在 M1.4 关闭。

## 移交后续阶段与手工门控

- [M2 阶段验收](archive/m2-plan7-cli-acceptance/README.md)已覆盖 M1 移交的七车道选择、请求头和 token 上限、附件发送、OpenCode 目录刷新、工具装配、记账与重启恢复。历史条目中的显式 `-install`、`projectmd`、`fileroute`、`friction` 和会话提炼已接入。以下保留阶段边界与未验证项。
- **M3（TUI + upgrade）**：交互式 TUI、升级入口、`/model refresh` 与模型选择器、键位集成、Windows 交互 PATH 提示、`skill drafts show` 相似度检索。
- **M4（编排）**：子代理派生与 `Tracker::adopt_child`、工作树、`goal`、`autopilot`、定时任务及四个保留工具名。
- **M5（表面 + 运维）**：`keys`、`serve`、ACP、RPC、`-dream` 与 `-benchmark` 入口，ASR / TTS 语音前端及冻结前端契约适配。M6 承接完整评测与发布验证。
- **手工在线门控（永不进 CI，当前均为「未运行（未验证）」）**：DeepSeek 5 项（Chat / ChatStream / Files / TTS / ASR，见 `crates/arbitrate-deepseek/tests/smoke_manual.rs`）与 OpenCode 3 项（目录连通 / 聊天用量 / 网关计费资格，见 `crates/arbitrate-llm/tests/opencode_smoke_manual.rs`，须使用 `--release` 并核对控制台账单来源）。M2 的 `tests/m2_acceptance.rs::live_deepseek_smoke` 也未运行，需要同时提供 `SEEK_SMOKE=1` 和 `DEEPSEEK_API_KEY`。未补齐实测证据前不得声称在线或计费行为已确认。

# 延后登记（M2.5 末）

M2（状态 + 工具 + Headless Agent + 首个可用 CLI）全部 7 份子执行计划（M2.0–M2.5，Plan 1–Plan 7）已于 2026-12-16 全量合入 `main` 并签收（收口 PR #18，合并提交 `db266c2f91a3490023afacf9eb2b8e16ac2275ea`，最终实现 `8e458e37a42fa21b050da6c966e0f15971dc140d`，三平台原生 Push CI `49749303032` / PR CI `49749313867` 全绿）。全阶段能力与场景核对见 [M2 测试矩阵](m2-test-matrix.md#m2-全阶段覆盖核对与签收汇总)。

## 本阶段已关闭事项（M0 / M1 移交至 M2 全部落地）

- **持久化状态与导出（Plan 1–Plan 3）**：Rust 自有 `schema_version = 1` 存储契约（`m2-state-schema.md`）、`assets`（路径守卫、32/100 MiB 上限、非普通文件/链接拒绝）、`session`（单写者 `<id>.lock`、四入口恢复矩阵、`--no-save` 三目录快照无盘验收、损坏矩阵）、`sessionexport`、`memory`/`soul`、`checkpoint`（Git + File CAS `undo`/`redo` + `keep-checkpoints`）、`skill`/`skillmgr`/`skillstats` 与 `project_identity`。
- **成本锁定与核心接线（Plan 5–Plan 7）**：`cache::Tracker` 生产接线（`TurnEnd` → `record`，搜索/路由 → `record_flat_cost`，会话保存 `cumulative_cost_usd` 并在 `-resume` 经 `set_base_locked` 恢复）；`projectmd` 规范工作目录调用、`diff` 输入限制（1 MiB / 1,000,000 LCS 单元）、`sysprompt` 品牌最小适配、`fileroute`、`friction` 与 `distill` 记忆提炼基础能力。
- **工具层、安全边界与 Agent 运行时（Plan 4–Plan 6）**：权限双轴与 `memory_recall` 调度/效果分离、`askuser`、三平台沙箱能力矩阵（含 Linux Landlock trampoline fail-closed）、`bgjob`、`fsobserve`、`lspclient`、24 静态工具与 MCP 动态桥（含 M4 四保留名守卫与单缓冲区信任门控）、双车道 `Agent` 循环、15 类内部事件全集覆盖与 `suggester` 请求期校准。
- **Headless CLI、子命令与发布门禁（Plan 7）**：7 条模型服务路径、OpenCode 启动刷新与无盘内存发布、10 类公开 `-json` NDJSON 投影、7 组顶层子命令（`session`/`memory`/`checkpoint`/`undo`/`redo`/`skill`/`hooks`）、无 key 短路 `-install`（含 `pathop` 替身 `ProcessPathUpdate` 部分成功恢复与非 Windows 拒绝）、M3/M4/M5 显式 `"not yet implemented"` stub，以及 Linux musl 静态构建、ELF 无 `PT_INTERP`/无 `DT_NEEDED` 与 `-version` 冒烟门禁。

## 移交后续阶段与存留细项

- **M3（TUI + upgrade）**：
  - `arbitrate-tui` 交互终端 UI、askuser/permission TUI 弹窗、`clipimage`、`/model refresh` 与模型选择器、`keymap` TUI 集成。
  - `skilldistill` 交互技能提炼、`skill drafts show` 相似度计算、`/distill` 交互审阅。
  - `upgrade`/`upgradecheck`、构建期 `RELEASE-CHANNEL.json` 独立发布源校验、Windows 交互 PATH 提示（`maybeWindowsPATHPrompt`）、UNC host/share 段 `..` 保护与 Windows PATH Unicode 大小写比较规则。
- **M4（编排）**：
  - `subagent`（真实 `AgentSpawner` 注入、`Tracker::adopt_child` 生产调用方、子代理权限 `tighten` 单调收紧）、`worktree`、`goal`、`autopilot`、`routines`（cron 调度与自动 tick）。
  - 4 个保留工具（`agent`/`enter_worktree`/`exit_worktree`/`schedule_wakeup`）及 `worktree`/`cron`/`agents` 顶层子命令。
- **M5（表面 + 运维）**：
  - `rpc`、`acp`、`controlplane`（`serve`）、`servecli`、`keyscli`、`-dream`/`-dream-write` 与 `memory/dream.go` 跨项目 L 层审阅流、`-benchmark`。
  - ASR / TTS 语音前端接线及冻结 `assets/webfrontend.html` 的 HTTP/SSE/JSON/RPC 接口契约适配。
- **M6（全量验收 + 发布）**：
  - Rust eval/benchmark、在线前缀缓存正对照、三平台正式发布构建与发布仓库身份实测。
  - 存量 `reference/upstream/` 3 个历史 Go 文件（见文首 `# 上游 Go 源码清理`）的替换与清理。
- **既有轻量记录（不阻塞阶段签收，后续按需处理）**：
  - `TurnRecord` 的 `model`/`tier` 审计字段按后续导出需求再增补（D3-5）；`agenttypes` 逐条目目录 IO 错误跳过与 `seal()` ~1 ulp 显示漂移维持 M0 既有决议；后续改动 `i18n` / `projectmd` / `pathop` 时按 M0 登记补齐对应边界用例。

## 手工在线门控总表（共 9 项，永不进 CI，均为「未运行（未验证）」）

| 来源阶段 | 测试位置 | 覆盖项 | 触发条件 | 当前状态 |
| --- | --- | --- | --- | --- |
| M1（DeepSeek 5 项） | `crates/arbitrate-deepseek/tests/smoke_manual.rs` | Chat / ChatStream / Files / TTS / ASR | `#[ignore]`，`SEEK_SMOKE=1` + `DEEPSEEK_API_KEY` | **未运行（未验证）** |
| M1（OpenCode 3 项） | `crates/arbitrate-llm/tests/opencode_smoke_manual.rs` | 目录连通 / 聊天用量 / `--release` 网关计费资格 | `#[ignore]`，`SEEK_SMOKE=1` + 对应凭据 | **未运行（未验证）** |
| M2（Headless 1 项） | `tests/m2_acceptance.rs::live_deepseek_smoke` | `arbitrate -p` 真实 DeepSeek 在线冒烟 | `#[ignore]`，`SEEK_SMOKE=1` + `DEEPSEEK_API_KEY` | **未运行（未验证）** |

> 未补齐实测证据前，不得声称真实外部服务调用、在线计费资格或在线前缀缓存命中率已验证。

# M3 收口核对

M3 已于 2026-12-22 按[验收矩阵](m3-test-matrix.md)签收（补验 PR #26，合并 SHA `361cf2e`）。本次仅延后三平台真实终端手测，不阻塞 M4。

| 来源 | 已合入的实现 | 验收边界 |
| --- | --- | --- |
| M0、M2 | Windows UNC 卷根保护、Unicode 简单大小写折叠、交互 PATH 提示、用户键位加载和分发 | 内存后端覆盖 PATH，真实首次提示与自定义键位待验 |
| M1、M2 | Inline TUI、权限与问答、剪贴板、模型选择及实时目录刷新、手动与自动技能提炼、草案相似度和差异 | 三平台终端交互待验。上表 9 项在线门控状态不变 |
| M1、M2 | 共享升级服务、独立渠道、检查缓存、校验与替换 | 回环源与 Windows 原生 CI 已覆盖替换和重启。Linux 与 Windows 终端操作仍须单独取证 |

- [ ] **TODO · M3 三平台真实终端手测（尚未执行）**。按 [Plan 5 手测清单](archive/m3-plan5-tui-integration/README.md#真实终端手测) 逐项核对 macOS 原生滚动、复制与键位，Linux musl、剪贴板降级与升级试运行，Windows Terminal 中文输入、conhost、首次 PATH 提示和运行中升级。将实测证据回填原清单，完成后再勾选本项。原生 CI 结果单独保留。

保留 [Plan 4](reviews/m3-plan4-tui-engine-code-review.md) 的剪贴板替身及 [Plan 5](reviews/m3-plan5-tui-integration-code-review.md) 的 MCP、后台任务间歇失败记录。复现时保留平台、并发负载、子进程启动时长和原始错误。

后续归属沿用 [M3 阶段边界](plans/m3-tui.md#1-阶段概述) 与 M2 移交清单。M4 接入目标循环、子代理、工作树、调度、徽章和通知。M5 接入远程协议、Web、运维命令和语音。M6 验证正式发布源与发布构建、在线前缀缓存、Rust 评测及存量上游归档清理。旧数据与配置兼容始终排除。

# M4 收口核对

2026-12-30 [M4 归档](archive/m4/README.md)时，决定将 [Plan 6 T8](superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md) 的真实调度器手测延后。以下三项均未实测，不阻塞 M4 签收或 M5 开工。[模板校验、回环联调与冷启动记录](superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md#3-行为覆盖记录)仅作为自动化验证证据。

- [ ] TODO · macOS — launchd 用户 LaunchAgent。
- [ ] TODO · Linux — systemd 用户服务及定时器。
- [ ] TODO · Windows — 任务计划程序（Task Scheduler）。

按[调度指南](guide-cron.md)在获准的隔离用户或测试机上使用唯一任务名和临时数据根，保留已有任务。逐平台记录系统与程序版本、时间、注册与查询、手动触发、实际等待一分钟周期触发、首次启动时延、日志、运行计次、防重入、停用及清理结果。将证据附在对应项下后再勾选。

- M5 接手 Web/SSE、ACP 与真实语音输出。M4 保留可注入的语音回调，默认关闭。上面的 M3 终端手测及在线门控仍按原清单跟踪。

# 重写后技术债与协议演进清理（M6 之后）

> 以下条目属于**完成 M0–M6 等价重写与首版发布后**再安排的技术债清理与协议演进项，不改变 M5/M6 重写契约与既有门禁。

- [ ] **评估并清理遗留 `arbitrate -rpc`（stdio 3 方法自定方言）**：M5 阶段按重写等价契约与 [CLI 源码审计](cli-source-audit.md) 保留冻结的 3 方法 stdio 服务（`agent/prompt`、`agent/info`、`session/list`）；M6 签收后可结合实际使用情况决定是否弃用并移除该自定 stdio 入口（保留面向 `serve` Web 资产面的 `POST /rpc` 或随前端演进统一迁移）。
- [ ] **ACP 协议后续能力升级**：M5 先交付 ACP v1 基础协议栈（对齐 Zed / JetBrains / Paseo 现有握手、双锚定与模型切换）；M6 之后按需增量补齐 `session/request_permission`、`session/load`、MCP 透传及新版 ACP 远端能力。
- [ ] **新前端与跨 Agent 标准协议评估（AG-UI / A2A）**：M5–M6 保持冻结 [webfrontend.html](../assets/webfrontend.html) 的既有 HTTP/SSE/`POST /rpc` 接口不变；M6 之后若替换冻结前端，可评估增加 **AG-UI** 事件流适配层，并按跨 Agent 协作需求评估新增 **A2A**（Agent Card + HTTP Task）入口。
