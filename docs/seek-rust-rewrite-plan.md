# seek → arbitrate（Rust）重写总体计划（总纲 v2.9）

> **文档结构（总-分）**：本文是总纲，只维护总体架构、全局契约（Global Constraints）与各主阶段范围概要；各阶段详细拆分见 `plans/` 目录，**实时阶段进度、子计划状态与当前开工入口统一在 [MIGRATION.md](MIGRATION.md) 集中维护**（本文进度表仅在大里程碑收口时同步更新）。
>
> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task.

**目标**　用 Rust 完整重写本地锁定版本 Seek 的产品设计、功能和交互流程。新产品命令为 `arbitrate`，用户数据根为 `~/.arbitrate`，项目目录为 `.arbitrate`。

大纲、阶段计划、实现和验收统一遵循下文的[重写与评审边界](#重写与评审边界)。

**Architecture:** 单二进制多表面平台：CLI/TUI/浏览器(serve)/IDE(ACP)/JSON-RPC 五入口驱动同一 agent 循环；循环调用工具、经 DeepSeek-first 多 provider 层流式访问模型；session/memory/skill/checkpoint 持久化；plan/goal/autopilot/subagent/worktree/cron 编排大任务。Rust 用 cargo workspace（8 个 library crate + 1 个根 binary package，共 9 个 package）承接 Go 包边界，tokio 替代 goroutine，ratatui 替代 bubbletea。

**Tech Stack:** Rust (stable 发行版，edition 2024；M0 开工时选定具体 `x.y.z` 写入 `rust-toolchain.toml`，禁浮动 channel) · tokio · reqwest(rustls) · serde/serde_json · ratatui+crossterm · pulldown-cmark + 自研词法高亮（[D21](DECISIONS.md)） · landlock(Linux) · include_str!/include_dir!；提交 Cargo.lock，CI/发布构建均使用 `--locked`。

**本地源码参照**

- 所有设备统一使用 [UPSTREAM-REFERENCE.txt](../UPSTREAM-REFERENCE.txt) 的 `upstream_commit`。各设备可在 `UPSTREAM-REFERENCE.local.txt` 中仅覆盖仓库路径 `local_reference`，未配置时使用项目记录的相对路径。本机配置不提交。
- 以下上游路径均相对本地 Seek 根目录。只读查阅锁定提交中的 `docs/guide-architecture.md`、`docs/prd/`、相关源码和同包测试。即使本地 `HEAD` 不同或工作区有改动，也直接读取锁定提交的内容，无需切换分支或修改工作区。

---

## 设计基线（概要）

| 子系统组 | 成员 | 关键连线（已对源码核实） |
|---|---|---|
| 入口表面 | CLI(main.go) · TUI · serve 浏览器 · ACP · JSON-RPC | 五入口均 prompts/drives agent 循环 |
| Agent 运行时 | agent loop(pkg/agent) · tools(28 个) · sysprompt | agent→tools/llm/deepseek；tools⇢MCP 桥接 |
| 工作编排 | plan · goal · autopilot · subagent · worktree · routines | plan gates agent；goal runs turns（goal/agentworker.go）；autopilot→subagents→worktrees |
| 知识与状态 | session · 三层 memory · skills · distill · checkpoint | 沿用能力划分；Rust 存储格式独立定义，不承接上游历史数据 |
| Provider 与集成 | pkg/deepseek（一等公民）· pkg/llm（通用）· MCP | deepseek 禁依赖 llm（Go CI 强制）；llm→外部 Model APIs |

职责和调用关系以锁定版本的本地源码及设计文档为依据。

## 源码规模（实测）

非测试 Go **74,627 行** / 测试 Go **88,577 行** / 569 个 .go 文件 / ~60 包。最大包：tui 10,996 · tools 9,380 · cmd/seek 5,272 · controlplane 4,407 · routines 3,519 · memory 3,276 · subagent 3,108。

---

## Global Constraints（全局契约，所有阶段子文档隐含包含）

### 重写与评审边界

以下要求适用于后续规划、开发和验收。已实现的部分保留现状，后续开发触及时核查变更及其直接影响。评审规范更新本身不触发历史阶段重新签收。

- **重写开工前检查**。每台设备在编写或评审重写大纲与计划、实施重写或评审代码前，须确认本地 Seek 仓库可访问、锁定提交存在且所需文件可读。任一条件不满足时，立即停止相关工作，说明阻塞原因并请开发者补齐仓库、修正本机路径或补齐锁定提交，核实后再继续。不得用其他版本、网页、历史归档或项目文档代替源码核对。此检查仅适用于 Seek 重写，不适用于重写完成后的独立新功能。Rust 构建、测试和 CI 始终独立于本地 Seek。
- **设计与功能等价**。按阶段完整还原上游设计意图、职责关系、功能点和可观察行为，覆盖默认值、操作顺序、状态转换、副作用、错误、取消、重试、降级和恢复。Rust 可采用自身的类型、并发原语和模块组织。功能删减或语义变化须有明确的用户决策或已确认的契约依据。
- **零 Go 依赖**。原 Go 逻辑、生成器和测试用 Rust 重写。禁止引入 Go 源码、模块、工具链、运行环境和编译产物。依赖、构建脚本、代码生成、CI、测试、打包、安装、发布和产品运行均须在无 Go 环境下完成，禁止直接或间接调用 Go。上游源码与测试仅从本地 Seek 静态查阅。历史归档中的 Go 文件列为[存量清理项](deferred.md#上游-go-源码清理)，禁止复用或分发。
- **资产与产品身份**。既有 HTML、CSS、JavaScript、Shell、PowerShell 等非 Go 资产和脚本可以保留，须满足约束 8、10、11。命令入口、帮助、诊断、安装指令、调用示例和脚本中的产品命令统一为 `arbitrate`。参数和分发按约束 1 核对，冻结资产、环境变量、协议标识与上游路径按约束 10、13 保留。
- **逐项核对**。大纲将上游能力分配到负责阶段。[计划评审](workflows/plan-review.md)将本阶段设计、源码和测试场景映射到任务与验收标准。[代码评审](workflows/code-review.md)核对实际 Rust 实现、用例和结果。复用计划或测试矩阵记录证据、已批准的偏差和明确延后项的负责阶段。发现计划漏列的阶段内功能时，按计划缺陷处理。

### 全局契约明细

1. **CLI 行为契约**（二进制名 `arbitrate`，品牌名/路径按约束 4、10、13、14 适配）：完整入口分类、参数语义与退出码契约以 [CLI 源码审计](cli-source-audit.md#1-top-level-surface--cmdseekmaingo) 为权威（32 个单横线顶层 flag + **12 个预分发动词** `skill`/`memory`/`agents`/`session`/`checkpoint`/`undo`/`redo`/`hooks`/`worktree`/`cron`/`keys`/`serve` + **3 个位置入口车道** `acp`/`goal`/`autopilot`）。手写解析器严格区分三类分发顺序：**12 个预分发动词**先于顶层 flag 注册分发；普通入口在顶层 flag 解析成功（遇首个位置参数终止，故 `acp`/`goal`/`autopilot` 位于解析后的位置车道分发）并通过 `-yolo`/`-plan` 互斥校验后，依次检查 `version → upgrade/upgrade-dry-run/upgrade-force → upgrade-check → install`，命中即返回，不进入 provider/session 初始化（`cmd/seek/main.go:1009-1031`）。`-install` 是布尔 flag，不是子命令，不要求 API key。用 Rust 表驱动测试覆盖单双横线、布尔/赋值形式、位置参数终止、帮助输出流、组合参数优先级与错误退出码。退出码契约保留（`keyscli` 校验错误 exit 2；`serve` 0/1/2）；`resume`/`continue` 等只操作 Rust 创建的记录，不要求历史 Go 数据可用。
2. **前缀缓存纪律（架构 §4）**：静态工具 schema 使用字节常量；动态 agent 类型 schema 在启动时按注册表确定性生成一次，MCP schema 从服务发现结果取得，均在首次请求前按 Go 规则排序、冻结，禁会话中重建或重排；同配置跨启动字节一致。system prompt 会话内不可变；发送准备仅操作历史的副本，工具输出截断在工具内。镜像 `deepseek.StripReasoningContent` 的**条件规则**：始终清除 `predicted_next`；**保留带 tool_calls 的 assistant 消息的 reasoning_content**，其余消息清除 reasoning_content（锁定 commit 的 `pkg/deepseek/stream.go:308-323`，以函数行为及测试为准，勿沿用旧注释中的无条件 strip）。其他 provider 的翻译仍遵循各自 wire 契约。
3. **成本核算锁定**：每 turn 成本在 Record 时以当时 (model, tier) 锁定，渲染只累加不重算；中途切模型、峰谷跨界不得追溯改价（`internal/cache` 语义）。
4. **Rust 原生持久化，旧配置与数据隔离**：数据根 `~/.arbitrate`、项目级 `<project>/.arbitrate`；禁止为旧 Go 配置、项目文件及记录提供兼容解析、转换、导入、迁移、续写或导出。禁止自动发现或回退读取 `~/.seek` 与项目级 `.seek`。持久化目录布局与内部数据格式均按 Rust 自有规则定义，不要求沿用 Go 的 JSONL v3、字段序、路径哈希或布局；其中**由 Rust 管理且明确版本化的数据格式**从 Rust 初始版本独立编号（`schema_version = 1`）——包括 M2+ 持久化格式（session、memory、soul frontmatter、checkpoint、skill 元数据、信任库、审计日志、cron、plan 快照，详见 [m2-state-schema.md](m2-state-schema.md) §1.5）以及 M0 自有 `config.json`（[crates/arbitrate-core/src/config.rs](../crates/arbitrate-core/src/config.rs)：缺省版本按 `1` 处理，显式填写不支持的版本报错，保存时写出 `schema_version`）；**公开外部格式配置**（如兼容 `"mcpServers"` 契约的 `mcp.json`、`hooks.toml`）与显式例外格式（纯文本 `.arbitrate/project-id`、M1 既有 `opencode-catalog.json`）按各自契约校验，不套用 `schema_version`（详见 [DECISIONS.md](DECISIONS.md) D01）。保留必要功能：session 首行元数据与流式记录、图片/文档按资产引用、resume 重物化、原子写与损坏恢复；仅验证 Rust 创建→持久化→重启读取/续作的完整性。未来 Rust 版本间的 schema 演进另按版本规则管理；未知/不支持格式清晰报错，不静默当成空记录。
5. **分层禁令**：`arbitrate-deepseek` 不得直接或间接依赖 `arbitrate-llm`（CI cargo deny + cargo metadata 依赖图检查）。共享消息/usage 领域类型放 `arbitrate-core::types`；provider API 的 wire 编解码归 provider crate；core 自有 config 的 DTO/schema 归 core，session/memory/checkpoint 等 state 数据的 DTO/schema 归 state。领域类型可复用，不把上游 Go 序列化形状当作 Rust 磁盘格式契约。
6. **权限双轴（架构 §2/§8）**：Preference(Deny/Ask/Yolo) × Workflow(None/PlanAnalyze/PlanExecute)，冲突时 Workflow 优先；拒绝是工具结果不是错误；子代理权限单调收紧、spawn 深度=1。策略实现及 Action/Restriction 类型归属 `arbitrate-tools::permission`，供工具与 agent 共用；该模块不得反向依赖 agent，UI 审批与 checkpoint 接线通过回调注入。
7. **安全边界不简化**：资产名守卫（拒路径分隔符/`..`）；serve 仅 loopback+CGNAT 100.64.0.0/10（0.0.0.0 拒绝）+ token auth；ACP unattended push/PR 阻断；hooks trust；关键路径原子写（tmp+rename）。
8. **单静态二进制**：无 daemon/遥测/Python/Node 运行时；Linux musl；TLS 一律 rustls；git 等外部程序 no-shell 直接 Command。
9. **三平台**：macOS/Linux/Windows。sandbox：seatbelt(sandbox-exec trampoline)/landlock/no-op。
10. **静态资产、品牌与参考资料处置**：webfrontend.html 字节原样嵌入，暂保留页面内 seek 品牌；其 HTTP/SSE/JSON/RPC 客户端期望是 M5 的服务接口契约，由 Rust 接口 DTO 适配，不约束磁盘 schema。LICENSE/NOTICE 原样保留。运行时 sysprompt、i18n 消息值、4 个 builtin skills 及活动 docs/examples/README 中，产品身份、可执行命令名和默认数据路径适配为 arbitrate / ~/.arbitrate / .arbitrate；builtin skills 仅允许这些最小适配及自指语言事实修正（技能自述本仓库语言/CI 的句子按产品事实改写，触发范围措辞随之对齐；如 go-test-runner 的 "This codebase is Go…" 改为 Rust 与 cargo CI），不改变技能流程。i18n key 集合与格式占位符语义不变。禁止全局字符串替换：DeepSeek 名称、源码溯源、SEEK_* 环境变量及协议标识（如 X-Seek-Conversation）保留。M0 记录上游原件与活动资产的摘要及变更清单，后续改动可审查。上游 eval 场景、测试脚本与构建配置仅供静态分析。相关测试逻辑、评分器和测试框架用 Rust 重写。部署脚本使用 `arbitrate`。
11. **Rust 原生测试与验证**：可静态阅读上游源码、88.6k 行测试与 docs/prd 提取行为场景，按 Rust 边界重写单元/集成/端到端测试；历史数据兼容用例不移植，登记其排除原因。mock HTTP/SSE/MCP、时钟、进程替身、fixture 构造、快照、eval 评分器及 benchmark 均由 Rust 测试基础设施提供；禁止编译或运行 Go 程序、执行 Go 测试、采集 Go 输出、使用 Go 生成的黄金输出或进行双二进制对照。测试期望由显式行为/API/schema 规格定义，不能只录制实现当前输出来证明自身正确；所有自动化验收通过 Cargo/Rust 入口执行，teatest 场景重写为 TestBackend+insta/状态转换断言。
12. **阶段 stub 策略**：后续阶段才实现的子命令/面板显式报 "not yet implemented" 并非零退出，禁止静默 no-op；TUI 面板留 trait 接口。
13. **命名与源码参照**：二进制 `arbitrate`；Rust 仓库 `arbitrate-rs/`（本目录下新建）；crate `arbitrate-*`；数据根 `~/.arbitrate`；**环境变量沿用 `SEEK_*` 名称**（含 SEEK_HOME 显式根目录覆盖、SEEK_ACP_YOLO/SEEK_NO_UPGRADE_CHECK），不代表兼容或默认读取旧数据。M0 记录 UPSTREAM-REFERENCE.txt 的上游完整 commit、tag 与参考差异，仅作只读源码溯源，不是测试运行或数据兼容基线；本次源码评审参照 `cb27b90d2979f5f840526100b28ade586d034df9`。测试/性能基线由 Rust 自有版本生成并版本化，Rust 发布使用自身版本，见约束 14。
14. **独立发布与升级身份**：M0 在 workspace.package.version 固定 Rust 初始版本为 `0.1.0`，根 binary package 与 8 个 library crate 均继承；存储 schema 版本独立编号。升级只查询 arbitrate-rs 自身的发布源，**禁止以 whyiyhw/seek 作为升级源或回退源**。M3 以构建期 `RELEASE-CHANNEL.json` 固定 owner/repo、平台映射、产物及校验文件命名，详见 M3；版本号本身不表示发布渠道已就绪，发布仓库未配置的 dev 构建不自动检查，显式升级操作清晰报错且非零退出，`-upgrade-force` 也不能绕过发布源校验。配置仓库身份与上游源码参照分别记录；M6 正式发布前必须填入并验证实际 Rust 发布仓库，不能带占位身份发布。

---

## Crate 布局与依赖方向

```
arbitrate-rs/
├── crates/
│   ├── arbitrate-core/      # 叶子 util + 自有配置 + 领域类型 + cache Tracker（无网络无 UI）
│   ├── arbitrate-state/     # session/memory/checkpoint/skill/assets 持久化
│   ├── arbitrate-deepseek/  # 一等公民客户端（禁依赖 arbitrate-llm）
│   ├── arbitrate-llm/       # 通用 provider 层
│   ├── arbitrate-tools/     # Tool trait + permission + askuser 策略 + 工具 + mcp/lsp/sandbox/bgjob/worktree/routines
│   ├── arbitrate-agent/     # 循环 + sysprompt + hooks + suggester + 上层编排
│   ├── arbitrate-tui/       # ratatui 终端 UI
│   └── arbitrate-surfaces/  # rpc/acp/controlplane(serve)/sessionexport
├── src/                # bin arbitrate：main 分发 + *cli 子命令 + upgrade/dream/benchmark
├── assets/             # 冻结 webfrontend.html + 最小品牌适配的 builtin-skills
└── tests/              # Rust 单元/集成/契约/eval 测试与自有 fixture
```

依赖方向：core ← {deepseek, llm, state}；{core, state, deepseek} ← tools；{core, state, tools, deepseek, llm} ← agent；agent 及其下层 ← {tui, surfaces}；各层 ← bin。state 只允许依赖 core，不依赖 provider 或上层；deepseek/llm 各自只允许依赖 core；tui 与 surfaces 不互相依赖。M0 子文档列出 workspace 内部依赖允许表，并用 cargo metadata 检查实际直接/间接依赖，tools 不得依赖 agent/tui/surfaces。
循环解法（镜像 Go 接口注入）：`arbitrate-tools` 定义 `AgentSpawner` trait 及其请求/结果类型，agent 工具持接口，arbitrate-agent 注入实现；签名不能引用上层 agent 类型。permission 与 askuser 策略在 tools，UI 回调由 tui/surfaces 注入；routines 在 tools，执行入口通过回调/子进程接线，不依赖 agent。M2 的权限测试可在 tools 独立运行，M4 才注入真实 AgentSpawner。

Rust 模块按依赖边界拆分，不整包复制上游耦合：checkpoint 的 state API 使用本层破坏性变更/标签数据，由上层将 permission.Action 转换后调用；memory 的生命周期 hooks 适配及 distill/dream 模型推理编排归 agent，state 仅提供存储与领域操作，不引用 provider 或上层 hooks 事件类型。M2 实现记忆提炼基础能力，M3 接交互技能提炼，M5 接 dream CLI/审阅流程。

**关键技术映射**：bubbletea→ratatui+crossterm（Elm 手动映射）· glamour→pulldown-cmark + 自研词法高亮（D21）· goroutine→tokio · go:embed→include_str!/include_dir! · flag→手写解析 · landlock syscall→landlock crate。

---

## 主阶段概览（总-分索引）

| 阶段 | 主题 | 范围概要 | 规模(源 Go) | 阶段末交付物 | 子文档 |
|---|---|---|---|---|---|
| **M0** | 脚手架 + arbitrate-core | workspace/CI/资产复制/Rust 测试底座 + 15 个叶子包（paths/config/pricing/cache/frontmatter/i18n 等） | 参考源码 ~4.6k + 测试 4.2k | 可复现工程底座；core 测试全绿；Rust mock/fixture 基础设施就绪 | [plans/m0-scaffold-core.md](plans/m0-scaffold-core.md)（**已签收**，`527ec07`） |
| **M1** | Provider 层 | pkg/deepseek 全量（stream/retry/files/fim/search/vision/asr/tts）+ pkg/llm 四 provider + opencatalog 获取/缓存（llm）及纯数据（core） | ~3.7k | 双 provider crate，mock 测试全过，分层禁令 CI 生效 | [plans/m1-providers.md](plans/m1-providers.md)（**已签收**，PR #9 `a9cb906`；8 项手工在线门控未验证） |
| **M2** | 状态 + 工具 + headless agent | session/memory/checkpoint/skill/assets + 24 静态逻辑工具（20 目录含 MCP 桥，动态工具另计）+ permission/hooks/sandbox/suggester + agent 循环 + print 模式 CLI/-install | ~27k（最大） | **首个可用 CLI**：Rust 新建/重启/续作链路与 headless 行为验收 | [plans/m2-headless-agent.md](plans/m2-headless-agent.md)（**已签收**，PR #10/#12/#13/#15/#16/#17/#18，收口合并 `db266c2`；`live_deepseek_smoke` 手工在线门控未验证） |
| **M3** | TUI + upgrade | internal/tui 全量 + clipimage + skilldistill + upgrade + askuser UI 侧 | ~14k | 完整交互 TUI，Rust 场景测试与快照通过 | [M3 阶段拆分](plans/m3-tui.md) · [阶段验收矩阵](m3-test-matrix.md) · **已签收**（PR #21–#26，`361cf2e`，[手测 TODO](deferred.md#m3-收口核对)） |
| **M4** | 编排 | subagent/worktree/goal/autopilot/routines(cron) + 4 个工具（含 schedule_wakeup） | ~10.7k（含从 M2 移入的 wakeup） | 并行 worktree 子代理、goal 循环、零 daemon 调度 | [M4 阶段拆分](plans/m4-orchestration.md) · [阶段归档](archive/m4/README.md) · **已签收**（PR #34 收口，`d115b5b`，[调度器手测 TODO](deferred.md#m4-收口核对)） |
| **M5** | 表面 + 运维 | rpc/acp/controlplane(serve)/servecli/keyscli/dream/benchmark | ~7.2k | 五入口齐全；web 前端原样嵌入跑通 | [plans/m5-surfaces.md](plans/m5-surfaces.md)（占位概要） · [当前开工入口](MIGRATION.md#1-主阶段与当前进度总览) |
| **M6** | Rust 全量验收 + 发布 | Rust eval/benchmark / 自有存储续作终验 / 缓存实测 / 三平台发布构建 | 验收为主 | 满足 Rust 行为与质量门禁的发布产物 | [plans/m6-acceptance-release.md](plans/m6-acceptance-release.md)（占位概要） |

交付节奏：M2 末即有可用 headless CLI，M3 末即有完整 TUI；每阶段独立可验收、可暂停。

## 风险概览

| 风险 | 等级 | 对策 |
|---|---|---|
| Markdown 渲染效果偏差 | 高 | M3 首周用显式布局规则、Rust TestBackend/快照验收候选渲染器；必要时换 termimad/自写，不执行 Go 渲染器 |
| bubbletea 组件生态缺失 | 高 | 自写最小 widget；交互场景重写为 Rust 状态转换与布局测试 |
| 前缀缓存命中率劣化 | 高 | 静态常量/动态冻结 + 条件 reasoning 重放；Rust 确定性请求断言 + M6 缓存正对照与固定窗口实测 |
| 成本追溯重算 / 资产名穿越 / 存储损坏 | 中 | Rust Tracker 测试先行；名字守卫测试；Rust 存储往返/重启/损坏恢复测试 |
| Windows 终端/进程语义 | 中 | 三平台 CI 从 M0 起；镜像 Go windows 分文件 |
| 阶段间上游漂移 | 中 | UPSTREAM-REFERENCE.txt + 每阶段开工只读 diff 上游源码 |
| 工作量（74.6k+88.6k 行） | 高 | 阶段化交付，每阶段独立验收 |

## 修订记录

> 以下 v2–v2.3 为历史记录，其中 Go 格式兼容、Go 输出采集与 Go/Rust 比较要求均已被 v2.4 用户决策撤销，不再作为实施或验收要求。

- **v2**（评审修订）：assets/suggester 移 M2（会话格式与 agent 循环依赖）；upgrade 提前 M3（upgradecheck 依赖）；cache 成本锁定升为全局约束；scripts 处置三分类；补 StripReasoningContent、builtin 技能清单、stub 策略。
- **v2.1**（拆分前复审，实测 import 归属）：**friction 移 M2**（依赖 permission/tools/pkg/agent，非叶子）；**fileroute 移 M2**（依赖 assets）；wire 类型定址 arbitrate-core::types（使 cache 可留 M0）；keymap 纯数据留 M0，其依赖 tools/agent 的 Go 测试用例延后 M2/M3 移植。
- **v2.2**（品牌化，用户决策）：命令 seek→**arbitrate**、仓库 seek-rs→**arbitrate-rs**、crate seek-*→**arbitrate-***、数据根 ~/.seek→**~/.arbitrate 且无回退**（项目级 .seek→.arbitrate 同步）。约束 4 改为「格式兼容 + 路径隔离」，交叉兼容测试经 fixture 交叉复制；环境变量 SEEK_* 暂保留（wire 级契约）；上游 Go 引用保持 seek。
- **v2.3**（源码评审修订）：补全条件 reasoning 重放与动态 schema 冻结；permission 下移 tools，明确无环依赖；M0 只验收 core 格式、状态续作移 M2；schedule_wakeup 随 routines 整体移 M4（24+4 工具）；定义独立 Rust 升级身份；评测改用真实结果基线，缓存改为确定性字节门禁与在线配对对照；统一 8 library + 1 binary package、完整 CLI 清单、固定工具链与 Cargo.lock。
- **v2.4**（2026-11-20，用户决策）：取消 Go 历史项目文件与记录的兼容、导入、迁移及交叉读写；存储 schema 由 Rust 独立定义。测试用例直接用 Rust 重写，mock/fixture/eval/benchmark 全部使用 Rust；取消 Go 工具链、参照二进制、输出采集、双二进制对照与相关门禁。UPSTREAM-REFERENCE.txt 仅保留源码溯源。
- **v2.5**（P1/P2 闭环复核）：确认条件 reasoning、动态 schema、权限/存储适配拆分、M0/M2 边界、独立升级身份及 wakeup 阶段归属已在计划中闭环；旧 Go mock/交叉复制/评测基线问题按 v2.4 取消。补充 Rust 渲染 spike 与活动文档改写规则、工作日/周末计价与跨日测试；澄清 core 配置归属和不依赖缺失的 seek.md。阶段实际实现与测试结果仍须各阶段开工后验证。
- **v2.6**（M0 修正，后续阶段保持概要）：固定初始版本 0.1.0；明确冻结 HTML 与 builtin skills/i18n 的最小品牌适配规则；state 收紧为仅依赖 core，模型提炼编排归 agent。M0 同步资产审计、版本与依赖图门禁；M1–M6 仅补职责边界，包括前端契约、工具计数、-install、可选浏览器自动化及 opencatalog 归属；M6 文件更名为 acceptance-release。
- **v2.7**（命名与阶段范围复审）：区分工具目录名与对外注册名，M2 延后工具及白名单测试使用 agent/enter_worktree/exit_worktree/schedule_wakeup；明确 -install 为解析后、provider/session 初始化前短路的布尔 flag，保留互斥校验及 version/upgrade 优先级；M2 范围与验收概要显式包含 distill 记忆提炼基础能力。M1–M6 仍保持概要，不展开任务级实现。
- **v2.8**（2026-11-20，用户决策）：约束 10 扩展允许 builtin skills 自指语言事实最小修正。go-test-runner.md:8 自述句按产品事实改写（Rust + `cargo test --workspace --locked`，触发措辞对齐 frontmatter 的 Go tests），技能流程不变。M0 与 M0 计划 1 Task 6 同步：该技能 2 处替换，活动摘要重算。
- **M1 签收同步**（2026-12-02）：M1（M1.0–M1.4）经 PR #9（合并提交 `a9cb9060bb3a873d669cb788add748f963fbeb79`，冻结实现 `d9b5066560a5da520653d103affd765f7315ca6a`，三平台原生 CI [Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298) 全绿）签收；Global Constraints 1–14 保持一致，已回写 M0 §3（`arbitrate-core::types` 新增 `Message`/`ChatResponse`，`pricing::embedded_rate` / `budget::embedded_limit`）与 M1 验收状态（8 项手工在线门控显式登记为未验证），后续进入 M2（`plans/m2-headless-agent.md`）详细拆分。

- **v2.9**（2026-12-12）：统一设计与功能等价、零 Go 依赖、旧配置与数据隔离、非 Go 资产保留和 CLI 命令适配的评审要求。
- **M2 签收同步**（2026-12-16）：M2（M2.0–M2.5，Plan 1–Plan 7）经 PR #10（`8c25b9b`）、PR #12（`6420715`）、PR #13（`90e51ac`）、PR #15（`efbdf41`）、PR #16（`d5add6f`）、PR #17（`92c167e`）与收口 PR #18（合并提交 `db266c2f91a3490023afacf9eb2b8e16ac2275ea`，最终实现 `8e458e37a42fa21b050da6c966e0f15971dc140d`，三平台原生 Push CI [Run 49749303032](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/49749303032) 与 PR CI [Run 49749313867](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/49749313867) 全绿）全量签收；Global Constraints 1–14 与 [DECISIONS.md](DECISIONS.md)（`D01`–`D20`）保持一致，已在 [m2-test-matrix.md](m2-test-matrix.md#m2-全阶段覆盖核对与签收汇总) 完成 M2 全阶段能力与场景汇总核对并在 [deferred.md](deferred.md#延后登记m25-末) 收口阶段移交清单（9 项手工在线门控均显式登记为「未运行（未验证）」），后续具备进入 M3（`plans/m3-tui.md`）详细拆分条件。

## 执行约定

1. 实时阶段状态与当前开工入口统一以 [MIGRATION.md](MIGRATION.md) 为单一事实源；尚未开工的大阶段保持概要文档，开工前再做详细拆分。
2. 每阶段开工前：将该阶段子文档详细拆分（工作分解 + 接口契约 + 验收），再用 writing-plans 生成 task 级执行计划（`docs/superpowers/plans/`）。
3. 执行时每 task：按行为规格与上游对应源码/`*_test.go` 编写 Rust 测试（FAIL）→ Rust 实现（PASS）→ commit；不运行 Go，不以旧项目数据互通为门禁；失败走 systematic-debugging；阶段验收走 verification-before-completion。
4. 全局契约以本文 Global Constraints 为准；凡涉及全局契约或跨层契约变更的，在**变更发生的同一 PR** 同步回写对应的权威文档（全局契约回写本文 Global Constraints，跨模块决策回写 [DECISIONS.md](DECISIONS.md)，存储 Schema 回写 [m2-state-schema.md](m2-state-schema.md)，阶段接口回写 `docs/plans/m*.md` §3）；阶段总进度与延后汇总留到大里程碑收口时同步更新本文进度表与 [deferred.md](deferred.md)。
