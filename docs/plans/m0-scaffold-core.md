# M0 — workspace 脚手架 + arbitrate-core 叶子包（详细拆分）

> 状态：**M0.4 已签收（2026-11-25，`527ec07`），M1 契约回写已完成（2026-12-02，PR #9 `a9cb906`）。** 本文定义 M0 工作分解与契约，归档见 §2 M0.4。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约见其 Global Constraints，本文隐含包含）。

## 1. 阶段概述

**目标**：建立可复现的 Rust 工程底座，重写「无网络、无 UI、无重依赖」的叶子模块，并建立 Rust 原生测试与 fixture 基础设施。M0 完成后，下游 crate 有稳定的类型/配置/路径/计价基础；不编译或运行 Go，不采集上游输出，不兼容历史 Go 项目数据（总纲约束 4、11）。

**范围**：15 个 Go 包（~4.6k 行源码 + ~4.2k 行测试）+ 工程设施。

**阶段末交付物**：

1. `arbitrate-rs/` cargo workspace（8 个 library crate 占位骨架 + 1 个根 binary package，共 9 个 package），统一初始版本 `0.1.0`，三平台 CI 绿
2. `arbitrate-core` crate 全量实现，直接用 Rust 重写的单元/契约测试全绿
3. 静态资产按总纲分类入仓 + 资产摘要/适配清单 + UPSTREAM-REFERENCE.txt（仅记录上游源码参照）
4. `tests/fixtures/` 与 `tests/support/`：Rust 自有样例、mock 服务、固定时钟与临时目录辅助设施，以及行为测试清单

**前置依赖**：支持 edition 2024 的 Rust stable 发行版及目标平台构建工具，不要求安装 Go。开工时选定具体 `x.y.z`，在任何依赖解析前锁定并记录。

**为什么这些模块先做**：其职责不需要 provider/工具/UI（friction、fileroute 已移 M2）；paths/config/pricing/共享领域类型被下游引用，先明确 Rust 契约可避免后期返工。

## 2. 工作分解（WBS）

```
M0
├── M0.1 工程基础（先行，阻塞其余全部）
├── M0.2 Rust 测试基础设施与规格样例（M0.1 后可并行于 M0.3）
├── M0.3 arbitrate-core 移植（4 批，批内按依赖序）
│   ├── 批A 类型与路径基础：paths → config → frontmatter → agenttypes
│   ├── 批B 文本与引用解析：i18n · diff · imgrefs · filerefs · projectmd（相互独立）
│   ├── 批C 计价与统计：pricing → cache · budget（独立）
│   └── 批D 环境与键位：childenv · pathop · keymap(数据层)（相互独立）
└── M0.4 阶段验收（依赖 M0.1–M0.3 全部）
```

### M0.1 工程基础

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| workspace 骨架 | 根 Cargo.toml（workspace + bin arbitrate）、8 个 library crate 目录与 lib 占位；workspace.package.version 固定 `0.1.0`，9 个 package 均以 version.workspace = true 继承；rust-toolchain.toml 的 channel 固定具体 `x.y.z`（禁 stable/latest）；统一 workspace.dependencies，提交 Cargo.lock | `cargo check --workspace --locked` 通过；cargo metadata 中恰有 9 个本地 package，版本均为 0.1.0；构建不改 lockfile |
| 依赖禁令 | 依本节允许表建立骨架；Rust 图检查读取 cargo metadata，对 workspace 内部依赖执行允许表与传递依赖检查；state 仅依赖 core，禁止依赖任一 provider；permission/askuser 接口归 tools，AgentSpawner 签名仅用本层/下层类型，M0 不实现这些接口的运行逻辑 | CI 挂接；Rust 图检查用例覆盖合法/非法边及传递违规路径；不能只验证空规则文件存在 |
| CI | 三平台矩阵（macOS/Linux/Windows）：固定同一 Rust 版本，fmt --check + clippy -D warnings + test；clippy/test/build 使用 --workspace --locked；Linux 额外 musl 构建检查 | 三平台绿；CI/发布工具版本固定，禁止静默更新 Cargo.lock |
| 资产复制与适配 | webfrontend.html、LICENSE/NOTICE 保持原件；4 个 builtin skills 仅适配产品身份、命令名、默认数据路径及自指语言事实（go-test-runner 的语言/CI 自述句，总纲 v2.8）。建立资产清单，记录上游路径/commit/原件摘要、活动路径/摘要、逐项适配原因；上游 docs/examples/eval/scripts/构建配置作为参考分类存放，Rust 使用的说明与入口单独维护 | 冻结文件与原件摘要一致；技能差异只包含允许适配项，引用的命令按阶段可用性登记；活动 CI/构建/测试/发布入口均不调用 Go |
| 源码参照与测试清单 | UPSTREAM-REFERENCE.txt 记录上游 commit/tag/参考差异；Rust fixture manifest 记录场景、规格来源、schema 版本与摘要；上游仅作静态阅读 | 测试可在无 Go 工具链、无 seek 二进制的环境运行；历史数据兼容场景登记为不适用 |
| 仓库初始化 | arbitrate-rs git init、.gitignore（target/ 等）、提交规范沿用 conventional commits | 首个 commit 完成 |

**workspace 内部依赖允许表**（仅约束本地 package；外部库另受 core 无网络/无 UI 等职责约束）：

| package（省略 arbitrate- 前缀） | 允许直接依赖的本地 package |
|---|---|
| core | 无 |
| deepseek | core |
| llm | core |
| state | core |
| tools | core、state、deepseek |
| agent | core、state、tools、deepseek、llm |
| tui | core、state、tools、deepseek、llm、agent |
| surfaces | core、state、tools、deepseek、llm、agent |
| 根 binary package | 上述 8 个 library crate |

允许表覆盖 normal/build/dev 依赖及 cfg 条件分支；图检查需识别三平台目标的依赖，不能仅检查当前宿主激活的边。跨层集成测试放根 package，避免以 dev-dependency 引入反向依赖。正反例至少覆盖 core 反向依赖、deepseek→llm、state→deepseek/llm、tools→agent 及经中间节点形成的间接违规。M0 用构造图验证检查器，同时检查真实 workspace；不为占位 crate 强行添加所有允许边。

**职责边界**：state 只承担持久化与领域操作；memory distill/dream 的模型推理编排及 hooks 适配归 agent，M2 开始实现，M5 再接 dream CLI。M0 仅固定此边界，不提前实现 state/agent。opencatalog 的网络获取与缓存刷新归 M1 的 llm，core 仅提供纯价格/预算数据。初始包版本 `0.1.0` 与配置/存储 schema 版本分别定义；版本号不启用升级查询，发布源与升级实现由 M3 负责。

**品牌适配规则**：运行时文本与 builtin skills 按总纲约束 10 最小适配；i18n 在 M0 实施，sysprompt 在 M2 实施。仅更改表示本产品身份的 seek、可执行命令 seek 及默认 ~/.seek / .seek 数据路径；builtin skills 自指本仓库语言/CI 的句子按产品事实最小改写（go-test-runner.md:8，含触发范围措辞对齐，技能流程不变）；不改 DeepSeek、上游来源、SEEK_* 或协议标识。冻结 HTML 暂保留原页面品牌，不在 M0 处理其接口适配；HTTP/SSE/JSON/RPC 契约提取与验证归 M5，并作为 M5 开工前置任务登记。

### M0.2 Rust 测试基础设施与规格样例

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| Rust 测试辅助设施 | 固定时钟/ID、临时用户根和项目目录、Rust 子进程替身；测试不得依赖开发者真实数据或凭据 | 可通过 Cargo 单独运行，重复运行不互相污染 |
| mock provider/MCP | 用 Rust 实现可脚本化 HTTP/SSE/MCP mock，覆盖流式分片、usage/cache 元数据、工具调用、错误与重试；端点/传输在 Rust 构造器中显式注入 | mock 自测通过，可记录并断言请求；不启动 Go server/harness |
| 事件流规格 | 静态分析功能文档后定义纯文本、工具调用、权限拒绝、plan 四类预期事件与状态断言；M0 只准备样例和辅助类型 | 样例有明确期望与来源；M2 再用 Rust agent/CLI 执行，不依赖尚未实现的运行时 |
| 本地格式样例 | 按 Rust 自有 schema 构造 core 配置/消息样例；定义 session/memory/checkpoint/资产等 M2 场景清单，含重启、损坏、未知版本、资产缺失 | M0 验证 core 自有类型；state 数据由 M2 的 Rust 构造器/存储 API 创建，无 Go 数据导入样本 |
| 快照纪律 | 固定时间/ID 优先；必要归一化仅作用于明确列出的非确定字段，禁止改写消息正文或隐藏错误 | Rust 快照与预期断言可审查；不做 seek/arbitrate 路径转换 |
| CLI 契约清单 | 静态阅读 main.go 完整注册块（本次核对 948–988）、解析后分支（1009–1031）和子命令 FlagSet，整理参数、默认值、帮助流、退出码、初始化短路顺序与所属阶段；以 Rust 表驱动用例描述 `-list/-version/-h`、错误参数及组合参数优先级。`-install` flag 归 M2，在解析成功及互斥校验后按总纲顺序、provider/session 初始化前短路，不要求 API key；Windows 交互 PATH 提示归 M3，底层 pathop 能力归 M0 | 清单区分子命令预分发与解析后 flag 短路；各入口实现时执行 Rust 测试，阶段前显式 stub，不采集 Go 帮助/退出码输出 |

> fixture 与辅助代码使用 Rust，按自有规格/schema 版本化，后续阶段按能力补充；期望值不能只由待测实现自动录制。通过 SEEK_HOME 显式指定临时测试根，项目目录也使用临时目录；不读取或复制真实 ~/.seek、项目 .seek 或用户 ~/.arbitrate。本阶段只建立测试底座，不要求 M2 的 state/agent 已可运行。

### M0.3 arbitrate-core 逐包分析（15 包）

每模块统一工作模板：**从行为规格提取场景 → 编写 Rust 测试 → 确认 FAIL → Rust 实现 → PASS → 自有格式/边界核对 → commit**；上游测试代码只读参考，不运行。

| 参考包 | 源码行 | 测试行 | 职责（源自包注释） | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|
| paths | 447 | 261 | Rust 用户数据目录唯一事实源（~/.arbitrate，无回退） | 无 | 独立定义目录布局与稳定项目标识；Rust 测试验证路径规范化、相同项目标识稳定、不同项目隔离及三平台 HOME 解析；不要求沿用旧路径哈希 |
| config | 486 | 456 | per-provider API key + 默认 provider 的 Rust 配置持久化 | paths | 自有 schema、默认值与错误处理；Rust 构造虚构 key 的 fixture，验证读写往返、未知版本、损坏处理与文件权限；不读取旧 Go config |
| frontmatter | 288 | 123 | SKILL.md / agents/*.md 的 Markdown+YAML frontmatter 共享解析器 | 无 | YAML 缺省字段/非法输入容错由 Rust 表驱动样例定义；是 skill/agenttypes 的契约基础 |
| agenttypes | 623 | 649 | 类型化子代理定义只读注册表（MD+frontmatter 声明可 spawn 代理类型） | frontmatter | 注册表扫描/去重/校验规则照搬；M4 subagent 消费此契约 |
| i18n | 224 | 273 | 视图层消息目录（en/zh 双表，英文兜底） | 无 | 保留完整 key 集合、英文兜底与格式占位符参数语义；消息值按约束 10 适配品牌/命令/路径。Rust 格式化方式可调整，但参数数量、顺序、类型与转义语义必须有显式断言；en/zh 同步核对 |
| diff | 230 | 130 | 两文本间 unified diff（edit 工具预览/回报用） | 无 | Rust 用例明确验证 unified diff 的正确性与边界，供 edit/TUI 共用 |
| imgrefs | 60 | 48 | 用户输入中图片文件引用检测 | 无 | 检测规则（扩展名/路径形态）照搬；M2 视觉链路消费 |
| filerefs | 118 | 166 | 文档引用检测（PDF/Word/PPT，DeepSeek 文件输入管线） | 无 | 与 imgrefs 同型；`@rich:` 变体识别；M2 fileroute 消费 |
| projectmd | 128 | 218 | 发现并加载项目 AGENTS.md（启动时追加进 system prompt） | paths | 发现顺序/层级规则照搬；影响 system prompt 字节稳定性（约束 2） |
| pricing | 588 | 547 | 峰谷计价窗口 + GLM/OpenCode 平价卡 | 无 | 以锁定源码的价目表与规则作为初始内置卡版本，不宣称为实时价格。初始时段规则：固定 UTC+8 的工作日 09:00–12:00、14:00–18:00 为峰时（UTC 01:00–04:00、06:00–10:00），区间左闭右开；按 UTC+8 判定周末，周末全天谷时；不含节假日表，订阅/平价卡不套峰谷折扣。**Rust 测试先行** |
| cache | 344 | 630 | 前缀缓存命中率跟踪 + **每 turn 成本 Record 时锁定** | pricing, 共享 usage 类型 | 约束 3 核心：切模型/峰谷跨界不追溯改价；Rust 锁定语义回归测试先行；命中率按 sum(hit)/sum(hit+miss) 计算 |
| budget | 190 | 93 | per-model 上下文窗口上限 + UI 告警阈值 | 无 | 模型→窗口映射表照搬；纯数据 |
| childenv | 203 | 257 | arbitrate 派生子进程的环境构造 | 无 | 环境过滤/注入规则照搬；保留 SEEK_* 约定，默认数据路径适配 arbitrate（安全相关：key 泄漏防护语义不简化） |
| pathop | 236 | 98 | 路径操作与 Windows 用户 PATH 底层辅助（平台分文件） | 无 | Go build tags → Rust cfg；路径规范化边界（symlink/大小写/分隔符）；Windows PATH 去重/更新及可选环境变更广播，测试注入注册表/通知替身，不修改开发者真实 PATH；CLI 与交互提示分别由 M2/M3 接线 |
| keymap(数据) | 468 | 279 | 键位定义/解析（actions/parse） | 无（数据层） | M0 用 Rust 重写纯数据用例；需要 tools/agent/UI 的 Rust 场景登记到 M2/M3，不因上游测试 import 引入上层依赖 |

**批序理由**：批A 是下游最大公约数（paths/config 被所有 crate 引用，frontmatter 是 skill/agent 契约）；批C pricing 先于 cache（cache import pricing）；批B/D 相互独立可并行。

### M0.4 阶段验收

M0.4 于 2026-11-25 签收。归档标签为 `archive/m0-plan4`。原本地验收提交 `a6f7b3d` 在 macOS 上通过 294 项测试，0 失败，1 项原有忽略。GitHub Actions 对 `main` 的 `527ec07` 完成 Linux、macOS、Windows 原生验证，Windows 原生构建和 Linux musl 检查均通过。[交付归档](../archive/m0-plan4/README.md) · [延后登记](../deferred.md)

- [x] arbitrate-core 的 Rust 单元/契约测试全绿（keymap 延后场景登记清单）
- [x] Tracker 成本锁定回归：flash→pro 切换、峰谷跨界序列，cumulative = 各 turn 锁定价之和
- [x] pricing Rust 固定时钟测试覆盖工作日峰谷起止边界前/中/后、UTC 与 UTC+8 跨日、周五→周六/周日→周一、周末全天谷时和不参与折扣的平价卡；初始卡版本/时段规则可追溯
- [x] core 的配置与领域类型可在 Rust 内往返，字段含义/默认值由规格断言，不要求 Go 可读；未知 schema 与损坏输入有明确行为
- [x] Rust mock/固定时钟/临时目录辅助设施通过自测；state/agent 的样例与场景清单明确交由 M2 验收
- [x] Rust 项目标识测试：规范化路径与标识稳定，项目间不串数据；无旧哈希兼容要求
- [x] i18n en/zh key 集合、兜底与格式参数语义通过 Rust 测试；产品身份/命令/路径完成适配，保留项与资产变更清单一致
- [x] 冻结 HTML、LICENSE/NOTICE 原件摘要一致；4 个 builtin skills 的原件/活动摘要及最小适配差异可追溯；UPSTREAM-REFERENCE.txt 就位；测试/CI 无 Go 工具链或二进制依赖
- [x] 三平台 CI 绿（fmt/clippy/test + musl 检查）；具体 Rust 版本、Cargo.lock、--locked 与依赖图正反例检查通过；包含 state→provider 禁令与三平台 cfg 边
- [x] cargo metadata 验证 9 个本地 package 统一继承初始版本 0.1.0；配置/状态 schema 版本独立，不以包版本代替
- [x] pathop 的 Windows PATH 去重/更新/广播通过 Rust 替身验证，不污染真实用户环境
- [x] 延后事项登记：Rust 自有状态重启/resume、distill 记忆提炼基础能力与 sysprompt 适配、-install flag 及初始化短路测试（M2），keymap 集成场景（M2/M3）、Windows 交互 PATH 提示（M3）、friction/fileroute（M2）、schedule_wakeup/routines（M4）、冻结前端契约提取与接口适配（M5）；旧 Go 文件/记录兼容测试明确排除

## 3. 接口契约（供下游 crate 消费， prose 定义）

| 模块 | 能力 | Rust 语义与验证要求 |
|---|---|---|
| arbitrate-core::paths | arbitrate 根目录、稳定项目标识、session/资产/技能目录定位 | Rust 自有布局与项目标识；无 ~/.seek 或项目 .seek 回退；三平台规则显式测试 |
| arbitrate-core::config | Config 读写 | Rust 自有配置 schema、默认值、版本与错误策略；不提供旧格式导入/迁移 |
| arbitrate-core::types | 共享消息/usage 领域类型（M1.0 已新增 `Message` / `ChatResponse`，复用 M0 `Usage`） | 可携带 reasoning、预测与资产引用等语义；不绑定 Go serde 形状；provider wire codec 已由 M1 实现，state DTO/agent 事件由 M2 实现 |
| arbitrate-core::pricing | 峰谷判定、单 turn 计价与只读静态表访问（M1.3 新增 `pricing::embedded_rate`） | 使用版本化内置卡；输入 (model, usage, UTC 时刻)，内部按固定 UTC+8 的工作日/周末与半开区间判 tier，输出美元估算成本；无网络/实时价格依赖，卡更新不能重算已锁定 turn；`embedded_rate` 直接读取编译表，不受运行时覆盖影响 |
| arbitrate-core::cache | Tracker：record(turn, model, tier, usage) / hit_ratio / cumulative_cost | record 时锁定成本；cumulative 只累加；Rust 算术断言验证 usage 与成本 |
| arbitrate-core::frontmatter | MD+YAML frontmatter 解析 | 由显式有效/无效 Rust 样例验证；skill/agenttypes 共用契约 |
| arbitrate-core::i18n | 消息目录查询 | en/zh 全量，英文兜底；key 集合不变；消息值适配 arbitrate，格式参数语义不变，品牌例外见约束 10 |
| arbitrate-core::pathop | 路径规范化与 Windows 用户 PATH 更新/广播辅助 | 平台职责通过 Rust cfg 隔离；系统读写/广播可注入替身，命令与交互流程留给 M2/M3 |
| arbitrate-core::{diff,imgrefs,filerefs,projectmd,budget,childenv,keymap} | 文本/数据处理、窗口基线与项目说明读取等基础能力（M1.3 新增 `budget::embedded_limit`） | 按明确输出格式/检测规则/数据表编写 Rust 用例，不运行上游实现；`budget::embedded_limit` 只读访问静态编译表，不受运行时覆盖影响 |

## 4. 风险与对策（阶段内）

| 风险 | 对策 |
|---|---|
| Rust 项目标识不稳定或目录串用 | Rust 表驱动测试覆盖相对/绝对路径、别名、平台分隔符及隔离规则 |
| 只照搬上游测试，遗漏 Rust 自有边界 | 建立行为→Rust 用例清单；历史兼容场景排除，增加自有 schema/损坏输入/未知版本场景 |
| keymap 测试延后造成覆盖缺口 | 延后清单显式登记，M2/M3 验收时补验 |
| YAML/JSON 边界（锚点、数字精度、确定性） | Rust 显式样例与属性/往返断言，不以 Go 编码器输出为期望 |
| 上游漂移 | UPSTREAM-REFERENCE.txt + 开工前只读源码 diff，按需更新行为规格与 Rust 用例 |

## 5. 工作量估计（粗）

上游参考规模为源码 4.6k + 测试 4.2k 行；Rust 测试按场景重写，不以行数一一对应或旧格式兼容为目标。工程设施与测试底座约占总工作量 25%；pricing/cache/config/paths 的边界测试预留额外核对时间。

## 6. 后续

开工前：本文 §2 各工作项 → writing-plans task 级执行计划（含完整代码与测试步骤），存 `docs/superpowers/plans/`。接口签名变更回写本文 §3 与总纲。
