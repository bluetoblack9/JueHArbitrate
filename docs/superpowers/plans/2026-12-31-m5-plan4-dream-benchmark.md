# M5 Plan 4　Dream 记忆提炼与 Benchmark 自举评测

**目标**　交付 `arbitrate -dream [-dream-write]`、会话启动时的自动 Dream、`arbitrate -benchmark <self-hosting|fim-patch> [-benchmark-out <path>]`。复用 Rust 会话、权限、缓存和存储。两项预设只操作隔离的 Rust 工程。

## 1. 基线与分工

- 从 [迁移表 §3.4](../../MIGRATION.md#34-m5) 的 M5.3 批 C 起读。[总纲](../../seek-rust-rewrite-plan.md#重写与评审边界)、[阶段约定 §1、M5.3、§3.2、§4、§7](../../plans/m5-surfaces.md)、[CLI 审计](../../cli-source-audit.md)、[决策](../../DECISIONS.md) 和 [Schema §2、§3、§9](../../m2-state-schema.md) 共同约束本计划。
- Rust 基线 `main @ 58cc11956052afc3ffd463a50b8940e7f859ecfd`，已有 Plan 1 底座、Plan 2 RPC 和 Plan 3 ACP。与 Plan 5 并行，不改 controlplane、serve、前端和共用清单。Plan 8 负责 M5 汇合验收，[M6 Plan 3](../../plans/m6-acceptance-release.md) 负责在线实测和基线归档。
- 本机从 `UPSTREAM-REFERENCE.local.txt` 的路径读取，缺省用[仓库记录](../../../UPSTREAM-REFERENCE.txt)。只读核对本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`。下文上游路径均相对此提交。开工前若缺库、缺提交或关键文件不可读，停止并请开发者补齐。以锁定源码、同包测试核实实际行为，PRD 用于理解设计。
- 只写 Rust。实现、fixture、验收与预设均不得引入 Go 代码、工具链、编译、运行、生成物或输出对照。沿用锁文件和现有依赖，保留三个冻结 Web 资产原始字节。只使用 Rust 自有 `~/.arbitrate`、项目 `.arbitrate` 和显式覆盖 `SEEK_HOME`、`SEEK_SESSIONS_DIR`，不探测、导入或兼容旧目录、旧配置与记录。协议标识及 `SEEK_*` 保留，用户命令、提示和路径使用新品牌。
- Agent 新增 `src/dream.rs` 及必要子模块，在 `crates/arbitrate-agent/src/lib.rs` 导出。会话启动接线限该 crate 的 `session.rs`、`memory_hook.rs` 或同级观察者。Benchmark 的累计量观察点、执行隔离与持久化目录分离也限 `session.rs` 及其私有子模块，不改变其他入口的计费与错误处理。根 CLI 新增 `src/cli/{dream,benchmark}.rs`，共享入口限 `mod.rs`、`headless.rs` 及必要的选路调用点。复用 state 的只读枚举、节奏与 Soul，不引入 state → agent 或网络依赖。

## 2. 执行任务

每项先按 §3 写失败用例，再补生产接线并复核。T1 和 T4 的纯逻辑可并行。T2、T3 复用 T1，T5 负责隔离，T6 统一接线，T7 最后签收。一个工作树内串行调度 Cargo。

### T1　Dream 输入、请求和输出

- [x] 对照 `internal/memory/{dream,distill}.go` 和 `docs/prd/archive/v1.md` §6，实现 `DreamInput`、项目与会话输入、`build_dream_user_message`、`Dreamer`。注入 [distill::ChatClient](../../../crates/arbitrate-agent/src/distill.rs)。缺客户端由构造约束排除。默认 `MODEL_V41_FLASH`，库允许显式 model 和最小来源数，空模型、非正门槛分别回退默认模型和 2。与 `TestDreamer_EndToEnd` 一致，按 `should_enable_thinking` 显式启用思考。手动和自动均不继承当前对话模型或旧 PRD 的 Pro 覆盖项。
- [x] 一次非流式 chat，仅 system、user 两条消息。按 `DreamSystemPrompt` 区分可证实的用户偏好与项目事实，拒绝泛泛描述、单项目推断及照抄，要求有来源的 JSON 数组，允许空数组。保留材料顺序、分区、项目 ID、原始条数、空项目集占位、条目名称与 tagline。跳过整条 stale 记录。非空正文把换行替换为空格后取前 400 字节。会话按 ID 分组，跳过 system，只取 role 和 content，限 300 字节。截断按原字节额度，保证合法 UTF-8 并追加省略号。不得发送 reasoning、工具参数或额外会话字段。
- [x] 只读第一个 choice 的正文。空响应、无 choice、传输错误、非法 JSON、错误类型分别可诊断。先 trim、去开头代码围栏，再跳到首个数组或对象起始符。单对象的 `trait` 为空时返回空，数组按原数组路径解析，空数组成功。用局部 DTO 接受 `trait`、`why`、`sources`、可选 RFC 3339 的 `first_seen` / `last_seen`，映射 [LCandidate](../../../crates/arbitrate-state/src/soul.rs) 的 `trait_text` 和可选 Unix 秒。复用 `arbitrate_tools::routines::trigger::parse_rfc3339_to_unix_secs`，零时间按缺失处理，不给缺日期候选补当前时间。保持磁盘 schema 不变。
- [x] 来源先 trim、丢弃空项，按小写去重计数，项目 ID 与 `session:<id>` 都计入。保留达标候选的原始顺序。大小写折叠仅用于门槛，展示使用 trim 后保留大小写的来源，由 `format_l_candidates_markdown` 精确去重、排序和渲染日期。显式校验中文 why、空来源、空结果、重复来源。
- [x] 共享一次推理的 180 秒上限，覆盖请求及客户端内部重试。监听调用方取消，及时丢弃 chat future。写入前再检查取消，取消后不启动新的写入。以可控时钟或短测试期限验证，不实等三分钟。

### T2　手动 Dream 与显式写入

- [x] 依据 `cmd/seek/{main.go:1065–1248,dream.go}`，使用现有 provider 构造与 `Lane::DeepSeek`。缺凭据沿用 provider 错误，有效的非 DeepSeek 车道给出 DeepSeek 专属诊断，均退出 1。显式 resume 优先于 continue，按 `Store::latest_id` 与 `resume::resume(..., false)` 只读校验，保留不存在、损坏和内存修复诊断，校验失败早于扫描。不得打开写会话、恢复执行或将历史重复注入。
- [x] 按 `internal/memory/project.go::ListProjects` 使用 [ProjectMemory::browse_projects](../../../crates/arbitrate-state/src/memory/project.rs)，按 ID 遍历，跳过坏项目、无清单和非法目录。根不存在或无有效项目、全部项目条目为空分别给出 stderr 提示并返回 0，其他根读取错误退出 1。按 `entries()` 非空选择项目，stale 在构造正文时过滤，单项目或仅有 stale 条目仍能触发手动调用。不读取归档。
- [x] 首次枚举有项目后，按 [Store::resolve/list/load](../../../crates/arbitrate-state/src/session/store.rs) 尽力采样。最新在前，先取最多 30 个头，再加载，坏会话跳过，不补第 31 个。每个会话先取原消息尾部最多 10 条，再按 T1 投影。会话库或列表失败降级为仅项目。此规则不吞显式续作校验错误。
- [x] stderr 报项目数、采样会话数与思考进度。零候选时 stdout 说明未达到双来源门槛，退出 0，即使要求写入也不加载 Soul。非空先向 stdout 打印候选数量与 Markdown。默认追加预览提示和 `-dream-write` 用法。预览不得创建目录、锁、会话、项目标记、catalog 或任何记忆文件，手动路径不推进自动计数。
- [x] 仅显式写入且有候选时，重新 `Soul::load_from_paths` → `merge_into_l` → `evaluate_pending` → `apply_maintenance`。复用 0.55 相似度与中文算法、来源合并和原子替换。缺首见日期保留，有日期且末次确认超过 30 天先过期，未过期且至少 3 个不同非空项目来源（排除 `session:`）且首见满 14 天才晋升。保持 Stable 既有正文及自定义章节。Pending 合并预算 2,000 token，Stable 存盘完整，后续注入按 450 token 截断并核对约 500 上界。保存成功才输出候选数、实际路径及非零晋升数。损坏、保存失败退出 1，不虚报成功。
- [x] `-no-save` 禁止自动落盘。手动 `-dream -dream-write` 的显式写入仍按 `runDream` 生效，只允许指定的 Soul 写入。单独 `-dream-write` 不触发 Dream。

### T3　会话启动时的自动 Dream

依据 [M2 Plan 6 移交](2026-12-12-m2-plan6-agent.md)、`cmd/seek/main.go:2107–2133` 与 `internal/memory/hook.go:485–571`。手动预览不创建会话，以下触发只属于正常会话生命周期。

- [x] 在 [SessionBuilder](../../../crates/arbitrate-agent/src/session.rs) 为允许保存、有项目记忆且具备 DeepSeek 客户端的主会话装配。接在每次根 SessionStart 的项目 GC 后，包含恢复和新会话，子代理初始化不重复触发。独立于 `SEEK_AUTO_DISTILL`。禁用、无盘、无项目或不支持的车道均不读写计数、不启动推理。
- [x] 复用 [memory::cadence](../../../crates/arbitrate-state/src/memory/cadence.rs) 的公开导出。按 `SEEK_AUTO_DREAM` 默认开启，真值及两个正整数覆盖沿用既有解析。加载全局 `DreamState` 后安全加一。默认满 20 次会话或距上次满 14 天即到期，没有上次时间时不触发天数条件。未到期保存计数。到期先清零并记录当前时间、尝试保存，再后台运行，即使无候选也不回滚。[Rust Schema §1.5](../../m2-state-schema.md) 覆盖上游 `TestDreamState_CorruptFileFallsBackToFresh` 的重置预期。文件不存在使用初态，损坏或版本错误由 state 报错，自动观察者跳过本次、不覆写原文件。保存失败遵照上游尽力处理。
- [x] 后台用全部可读项目数做前置判断，少于两个直接结束。再移除零条目项目，剩余至少一个即请求，不采会话尾部。复用 T1 与 T2 的维护函数，不向 CLI 或协议流发消息。无候选和失败均不影响主会话。复用 [skilldistill::auto](../../../crates/arbitrate-agent/src/skilldistill/auto.rs) 的任务所有权模式，推理不阻塞首轮，取消、关闭回收任务，不在持锁状态等待网络，不覆盖当前会话已冻结的提示快照。避免同一进程并行维护丢更新，遵守既有单文件原子写边界。

### T4　Benchmark 预设与报告

- [x] 以 `cmd/seek/benchmark.go:30–124` 为准。保留两个名称、任务目标与绝对 FIM 门槛，把描述和提示改成当前 Rust 仓库的真实路径。注册表同时用于任务查找和未知名称诊断。空任务名继续正常路由。胜出车道完成凭据构造和显式续作只读校验后，在隔离副本创建前校验任务名。非空未知名报告任务名与两种可选值，退出 1，不发送 prompt、不创建报告。已知任务需要写会话时仍须在取得独占写锁后复核续作数据，不复用未经锁确认的状态。
  - `self-hosting` 读 [cache.rs](../../../crates/arbitrate-core/src/cache.rs)，要求在 Tracker 上新增不与既有 `hit_ratio` 重名的累计比率方法，委托 `self.cumulative().hit_ratio()`，执行 `cargo test --locked -p arbitrate-core`，仅还原副本内该文件。最低 FIM 次数 0。
  - `fim-patch` 读 [types.rs](../../../crates/arbitrate-core/src/types.rs)，在 `Usage::hit_ratio` 后用 `fim_complete` 获取补丁、再用 edit 落盘，新增形如 `prompt=100 hit=80 miss=20 ratio=80.0%` 的摘要方法。执行 `cargo check --locked -p arbitrate-core` 并还原副本文件。最低 FIM 次数 1。两段都是交给模型的任务，不直接修改产品源码，不以硬编码工具调用代替评测。
- [x] 单独实现事件统计与报告生成，按 `runBenchmark` 使用单调时钟从调用 prompt 前计至事件流结束。每个 `ToolExecStart` 加一次总数，名称严格等于 `fim_complete` 时加一次 FIM，包含已开始但执行失败的调用。每个 `TurnEnd` 加一轮，只在第 5 个事件结束点记录一次累计 Usage。取消、错误也排空事件，`ErrorEvent` 按序保存错误，`AgentEnd` 不重复计数。一直读取到发送端关闭。`Run::interact` 的 `finish_reason=length` 会先发 ErrorEvent，之后仍可能提交、发 TurnEnd 和 AgentEnd。不能在任一事件上提前返回。`Run::drive` 失败时也可能仅有 ErrorEvent。EOF 时两者都没出现才判缺少结束信号，另查取消和提交失败。T6 负责提供用量，禁止向 runtime tracker 重复记账。

| JSON 键 | 来源及断言 |
| --- | --- |
| `task`、`description`、`status`、`turns` | 预设名、Rust 任务描述、`pass` 或 `fail`、本次结束的轮数 |
| `elapsed`、`elapsed_sec` | 同一时长四舍五入至毫秒的人类可读串（如 `0s`、`123ms`、`1.234s`、`1m0s`）与未舍入的浮点秒 |
| `prompt_tokens`、`completion_tokens`、`total_tokens`、`cache_hit_tokens`、`cache_miss_tokens` | 累计 Usage 的五个对应字段，total 不由其他字段重算 |
| `cache_hit_ratio`、`cache_hit_ratio_after_turn_5` | 整体 hit / (hit + miss)。第 6 轮起用最终值减第 5 轮快照后再算。未满 5 轮或增量分母不为正时后者为 0，零总量返回 0 |
| `fim_calls`、`total_tool_calls`、`fim_usage_ratio` | 开始次数、全部工具开始次数、二者之比，零调用返回 0 |
| `thresholds`、`thresholds_met` | 嵌套 `cache_hit_ratio_min=0.60` 和 `fim_min_calls=0/1`。未舍入的**整体**命中率和 FIM 绝对次数均达到各自门槛即 true。第 6 轮起的增量比例与 FIM 比率只展示 |
| `errors` | 非空时为字符串数组，无错省略。只有达到数值门槛且没有运行错误时 `status=pass` |

- [x] 对照 `benchmark.go:242–308`。先向 stderr 打印任务、状态、轮数、耗时、prompt 与命中/未中、比例、FIM 次数和门槛判定。第 5 轮快照存在才打印 turn 6+ 行，百分比保留一位小数。stdout 默认仅一个两空格缩进 JSON 加换行。`-benchmark-out` 非空则在调用目录解析相对路径，创建或截断指定文件，stdout 空。写入、编码或 flush 错误返回 1，不悄悄回退 stdout。
- [x] **报告判定和退出码分开测**。两数值门槛有一项未过时先完整输出，再报 `thresholds not met` 退出 1。两项达标、无错返回 0。锁定源码末尾仅检查 `!thresholdsMet`，因此仅有流内 `ErrorEvent` 且两项达标时，报告为 `fail`、`thresholds_met=true` 且进程返回 0。M6 必须检查报告状态，不能仅看退出码。显式取消、宿主启动/提交失败、无法正常收尾按 Rust 错误契约非零，已进入评测且输出可用时保留失败报告。运行错误不改变数值门槛的判定。
- [x] M6 的字段简表中 `cache_hit_after_turn_5` 与上游 JSON tag 不一致。按 M5 §3.2 输出表内长名，不添加别名。内存、锁定成本、版本及构建摘要由 M6 另行归档，不改变原报告。

### T5　隔离自举任务

- [x] 在 `src/cli/benchmark.rs` 或 `src/cli/benchmark/workspace.rs` 封装一次运行的资源所有权。记录调用目录、用户显式输出路径与源仓库确定的 HEAD。用根包已有 `tempfile` 在原仓库外创建独占临时目录，通过本地 Git 创建不共享工作树、索引和对象写入的独立副本（如 `clone --no-local --no-checkout` 后在副本检出指定提交，移除指回源仓库的 remote）。从子目录也定位到仓库根。预设使用本地 Git 和已提交的 Rust 工程，离线测试用合成仓库提供同名文件。只使用已提交内容，不复制未跟踪文件、凭据或调用者的 Git 配置。隔离 Git 环境中的工作树、索引、对象目录覆盖，避免写回调用者；命令用参数数组，禁交互，不联网。
- [x] 预检副本含 `Cargo.toml`、`Cargo.lock` 与对应预设的真实目标文件。源目录不可用、复制/检出失败、缺文件、目标经链接逃逸、取消均停止并清理。严禁回退到原仓库跑任务。调用方 cwd、索引、暂存、未暂存、未跟踪文件和分支不可被预设或其清理改变。唯一用户指定的报告文件按 T4 处理。不得在原仓库 reset、checkout、stash 或 clean。
- [x] 在装配项目上下文前确定副本规范路径。显式传给 SessionBuilder、项目加载、权限、读写、FIM、shell 与子执行器；子进程使用副本 cwd，不在共享运行时切进程 cwd。隔离构建输出，不能借继承的 `CARGO_TARGET_DIR` 或 Git 环境写回源树。在构建工具前以 `Policy::spawn_confined` 或等效约束固定写边界。文件策略不覆盖 shell，在 Benchmark 专属命令守卫中只接受预设所需的副本内检查、构建与单文件还原操作，拒绝调用目录绝对路径、复合命令与目录覆盖。把守卫传到子执行器，不能继承时不开放该旁路，保留工作流拒绝与子代理单调收紧。主、子命令均不得将任务重定向回调用目录。仅靠在提示词中要求还原文件不足以保护工作树。临时副本不提供对任意不受信任代码的操作系统隔离。
- [x] 在 SessionBuilder 启动早期区分 Benchmark 和普通会话。`ProjectGate` 与用户 hooks、MCP 发现早于工具白名单，不能只过滤注册后的工具。评测不启动不能约束到副本的外部 hook 或 MCP。对技能安装、持久调度、切换工作树及子代理等能够在副本外执行或写入的路径，在评测会话内只交付能沿用同一边界的能力。用户 `-tools` 只能在此基础上收窄，禁止把空交集解释为默认全开。正常会话装配保持不变。约束针对预设及其衍生操作，不改变用户既有任务的独立启动 tick 规则。
- [x] 预设成功、阈值不足、模型错误、取消、创建报告失败和部分初始化失败都要回收。停止在途命令、等待子进程退出，完成 T6 的 runtime 收尾后再显式关闭临时目录，清理失败给出可定位错误。不得删用户目录、既有工作树、其他并发任务或会话文件。测试用含空格路径与两个并行副本识别误清理。

### T6　真实入口、权限与逐轮保存

- [x] 复用 [args.rs](../../../src/cli/args.rs) 现有四个参数。按 [mod.rs](../../../src/cli/mod.rs) 和 [headless.rs](../../../src/cli/headless.rs) 删除 Dream 和 Benchmark 的 stub 与失去用途的 `FlagRoute::Stub` 分支，保留 `Entry::Stub` 的 serve。维持预分发、help、位置终止、互斥、快捷命令、theme 校验和 list。之后依次为 **Dream → autopilot → Benchmark → RPC → ACP → goal → 普通入口**。用一致的胜出条件驱动 `is_acp_lane`、`rpc::selected`、`uses_headless`、`run_with`、`execute`。不得仅凭 `flags.benchmark` 抢 autopilot。
- [x] 两入口都不读管道 prompt、不进入 TUI、向导、Windows PATH 提示、交互信任或普通 print/NDJSON。屏蔽落败的 ACP 环境覆盖、日志与 YOLO，跳过落败的 goal/autopilot 参数校验。只有修饰参数时继续正常分发，保留 `-benchmark=` 空值行为。沿用 `headless::run_host` 信号范围及一次性错误输出。
- [x] Dream 在 provider 构造和 T2 只读校验后提前返回，早于 catalog 后台刷新、会话、Agent、技能、项目初始化、自动提炼和调度。Benchmark 复用 provider、信号、工具白名单与既有会话装配，不以 DeepSeek 限制两种预设。真实 FIM 工具只在支持的车道使用，缺 FIM 不伪造调用。胜出后在 T5 副本上启动，复用既有 `-no-cron-tick`、`-no-save`、工作树和子代理门控，不因位置上出现 acp 跳过应有的启动流程。
- [x] 依据 `main.go:1674–1707,2264–2271`。仅本次 Benchmark 使用 `Preference::Yolo`，不解除 `Workflow::PlanAnalyze` 等限制。保留进入评测前用户或恢复会话的真实偏好，用 `builder.persisted_yolo` 排除临时提权写回。默认按会话语义逐轮保存。续作恢复 Rust 自有历史及锁定费用。无盘续作只读校验并继承明确的模型与模式，按上游不注入旧消息及累计量，使用新内存会话。显式报告文件和运行用隔离副本不属自动会话持久化。
- [x] 分离工具执行目录与持久化项目归属。运行目录及运行时系统提示以副本为准。对 `SessionBuilder::start_detailed` 创建会话和更新已有 writer 两处，新增仅供 Benchmark 使用的归属覆盖，避免把待删除的副本路径落为会话头 `cwd`。新会话归调用方规范目录，恢复时保留已存 cwd。仅元数据使用该值，不可据此给工具重新授权。将副本专属项目状态置于独占临时根，避免在用户 `projects` 下为每次运行留下孤立项目。启动前解析真实用户配置、凭据、显式输出、会话库与调用方目录，持久会话与账本按原规则保留。既有调度的读取与门控仍使用宿主路径，不能把副本交给延后任务。
- [x] 直接调用 `runtime.agent.prompt`，继承信号取消、模型超时与轮次限制。上游仅注释称有专用超时，实际用传入的 ctx，不套用 Dream 的 180 秒。对照 [Agent 提交顺序](../../../crates/arbitrate-agent/src/agent.rs) 和 [Ledger](../../../crates/arbitrate-agent/src/session.rs)，先提交再发 TurnEnd。持久化消息、模型、调用、usage、费用只经 Ledger 一次，沿用 Rust 提交失败停止续写的契约，不按上游警告后继续。保留已提交前缀，验证失败后可重新打开。
- [x] 按 `internal/cache/cache.go` 和 Rust `Tracker::cumulative` 保留有盘恢复基数及已收养子代理的累计用量。不能只加主代理的 `TurnEnd.usage`，也不能消费第 5 个事件时才读可能已前进的 tracker。为 Benchmark 在 `SessionBuilder` → Ledger 增加默认关闭、只读的提交观察点。包括无盘路径，每次成功提交、发送 TurnEnd 之前记录该轮累计快照，按本次顺序固定第 5 轮。只保存基数、第 5 轮和末次成功值，无须保留所有轮。最终累计量按相同口径读取，提交失败用最后成功值并检查 `runtime.agent.is_commit_failed()`。轮数和工具次数只算本次。处理预取消、流中取消、启动报错、流内错误和异常关闭，不能把取消后的 AgentEnd 当成功。排空事件、`wait_idle`、`runtime.shutdown()`、输出警告并完成 startup 和 refresh 收尾，释放锁及 T5 资源。

### T7　汇合与交付

- [x] 迁移 `tests/cli_scaffold.rs` 两个旧 flag 占位及四组组合断言，保留真实 ACP、RPC、autopilot、修饰参数、serve、帮助与非交互检查。在 `tests/cli_contract.rs` 补真实产品契约，不能只删除旧断言。检查共享入口、help、测试清单及新分支是否仍有相关 stub。
- [x] 按 §3 补实际用例、结果与偏差归属。向 Plan 8 交付入口回归，向 M6 交付报告契约和测试读法。推送前比较最新 main，若并行计划已合入，复核共享调用链和已有入口，实质变化后补跑所需门禁。依据[代码评审](../../workflows/code-review.md)及[集成流程](../../../AGENTS.md)记录本地结果、实现 SHA、三平台 CI 及归档。只更新本计划状态，不代签其他计划。

## 3. 行为覆盖与验收矩阵

以下均为待实施用例。测试采用合成 Rust 数据和临时目录，给旧路径放置可识别诱饵。真实二进制验证 argv 与退出码，复用 [host.rs](../../../tests/support/host.rs) 的子进程与 `Host.endpoint`、[mock_http.rs](../../../tests/support/mock_http.rs) 的本机回环脚本检查实际请求。Host 直入 `run_with`，不能替代真实入口测试。DeepSeek 用 Host 分别脚本化 `/chat/completions`、`/beta/completions`。Host 子进程含测试框架输出，不能把它当作产品 stdout 证据。JSON 独占 stdout 和文件模式空输出用真实 `arbitrate` 加兼容车道的回环 `-base-url` 检查。测试不使用真实 key、外部模型、用户仓库、用户 PATH 或全局 Git 配置。

| 锁定实现或测试锚点 | 任务及 Rust 验收 |
| --- | --- |
| `internal/memory/dream_test.go` 的 BuildDreamUserMessage、ParseLCandidates、FilterByEvidence、Dreamer、FormatLCandidatesMarkdown 各组 | T1，agent 的 dream 单测。覆盖双消息和思考开关、空材料、stale/system/推理排除、中英文截断、围栏和前导说明、数组/单对象、缺 trait、坏类型和空输入、首 choice、错误与取消。混合大小写和空白不增加证据数，项目加会话可入选，定制门槛 3。核对 Markdown 次序及日期 |
| 同包 ListProjects、SoulSetSections，`cmd/seek/dream.go`、`internal/memory/project.go` | T2，`tests/cli_dream.rs`。不存在、坏清单、根读取失败、全空、仅 stale、单项目、同时间会话、31 会话及 11 消息边界、坏会话不递补。断言请求内容和次数、stdout/stderr、退出码及全目录前后快照，包含无权限预览、零候选遇损坏 Soul、失败重试边界、取消 |
| `internal/memory/{merge,soul_maintenance}_test.go`，M2 矩阵 #3 | T2，`cli_dream` 和 state 的 `memory_soul`。先预览，再显式写，再新进程重读。核查 Pending 去重、中文相似度、满 14 天、恰好 30 天与超过 30 天、会话来源不计晋升、无日期不晋升、两个预算、Stable 与自定义段落、原子写失败和无盘显式写入 |
| `internal/memory/cadence_test.go` 的 Load/Save、IsDreamDue、AutoDreamEnabled、AutoDream 各组及 `hook.go` | T3，state 既有 cadence 测试、agent 新增 `tests/dream_auto.rs` 和 `memory_hook`、`session_runtime`。固定时间和 mock 核对默认与覆盖、损坏/版本错误跳过且原字节不变（T3 所列 Schema 偏差）、关闭/无客户端、未到期递增、到期先重置、单项目跳过、两项目仅一个非空、无会话尾、无候选、写回、首轮不阻塞、并发关闭及无盘/子代理隔离 |
| `cmd/seek/benchmark_test.go` 的 Thresholds_Pass/Fail、Report_JSONRoundTrip、EdgeCases、AfterTurn5Delta、ZeroTotalToolCalls | T4，根库 benchmark 单测走真实统计器。0/5/6/50 轮，零分母、60% 等号与略低、工具失败、FIM 0/1。前五轮合计 hit/miss 为 300/200，第六轮为 0/100 时整体 0.5、后段 0；另测整体通过但后段不足。模拟第六轮先于消费第五轮完成、已达标后 ErrorEvent、提交失败不计入失败轮、续作基数及第五轮前后的子代理用量、时长跨分钟、全部 JSON 键与类型及空 errors 省略 |
| `cmd/seek/benchmark.go` 的 presets 与 runBenchmark，M5 §3.2 | T4–T6，`tests/cli_benchmark.rs`。本地 Git 临时 Rust 仓库与回环 SSE，两个预设各验 pass/fail。录制请求验证 Rust 指令、工具调用、FIM 后 edit、逐轮保存和无盘。用 DeepSeek 车道同时脚本化 chat SSE 和 FIM 补全，验证 FIM 仅返回补丁参数，edit 才改变文件。另测 stdout 与文件二选一、stderr 摘要、未知名、不可写输出、未达标先报告、仅流错误与取消分开断言。用 `finish_reason=length` 的 SSE 复现 ErrorEvent → TurnEnd → AgentEnd，整体命中恰好 60% 的 self-hosting 仍记完整一轮、入账一次、门槛 true、报告 fail、退出 0。另测仅 ErrorEvent、无结束信号和取消后 AgentEnd |
| 同上及 Rust 隔离约束 | T5–T6，`cli_benchmark` 令真实工具修改副本且故意不还原，核实读回的是副本内容，shell 实际 cwd、写边界和环境生效。成功、失败、取消前后对比源 HEAD、索引、同一文件暂存与未暂存版本、未跟踪文件、其他副本。断言无残留子进程、会话锁、任务副本。覆盖启动失败、流中断、写报告失败。在临时用户目录布置会写源目录哨兵的 hook/MCP 替身，断言没有启动，测试空权限交集。副本删除后重开新会话和续作会话，通过 `Store::list_project` 验证项目归属，原目录不能因续作获得工具写权限。无需在线评测或嵌套重跑本仓库整套 Cargo |
| `cmd/seek/main.go:924–1248,1952–2308`、Plan 1 分发与 Plan 2/3 真实入口 | T6–T7，`cli_scaffold`、`cli_contract`、`cli_dream`、`cli_benchmark`。单双横线、赋值/空值、位置终止、修饰项单独、list/快捷操作/互斥优先。Dream 同时带 autopilot、Benchmark、RPC 或 acp；autopilot 压过 Benchmark；Benchmark 压过 RPC、acp、goal、`-p`、`-json`。验证 ACP 恶意干扰环境不生效、TTY 不交互、凭据与续作错误、未知工具退出 2、保存后不继承临时 YOLO，原 RPC/ACP/goal 照常 |

## 4. 本地验收范围与命令

M5 中间计划。开发期按需执行下列目标，新增目标写入后再执行。局部修复按调用链选测，记录输入版本、命令、平台和结果。各阶段不并发争用 Cargo 锁。

```sh
cargo test --locked -p arbitrate-agent --lib dream -- -q
cargo test --locked -p arbitrate-agent --test dream_auto --test memory_hook --test session_runtime -- -q
cargo test --locked -p arbitrate-state --test memory_soul -- -q
cargo test --locked -p arbitrate --lib benchmark -- -q
cargo test --locked -p arbitrate --test cli_dream --test cli_benchmark --test cli_scaffold --test cli_contract -- -q
```

本计划给共享 SessionStart 接入默认开启的后台任务，影响跨入口的持久化、取消和启动。按[计划评审 §4](../../workflows/plan-review.md#执行计划的本地验收范围)的公共能力升级条件，交付前在最终实现基线上做一次全工作区回归，覆盖上面全部定向目标及 core、state、tools、agent、根 CLI、RPC、ACP、TUI 的关联测试。重点检查 `cli_session_nosave`、`cli_plan_resume`、`cli_providers`、`cli_unattended`、`cli_rpc`、`cli_acp`、`cli_cron_startup`、`cli_pathprompt`、`skilldistill_auto`。同一基线已有完整证据时不再重复跑定向命令。Plan 8 仍须在最终汇合基线做阶段验收。

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
git diff --check
```

按[代码评审 §7](../../workflows/code-review.md)监控。冷启动可复用仓库内独立 target，保留统一的工具链与编译参数。不得为过门禁降低断言或临时调大产品时限。代码变更的 Linux、macOS、Windows 原生 CI 仍须全部通过。纯 Markdown 计划评审只核对路径、接口、测试映射和命令，不构建、不跑测试。

## Review Status

- 状态　已通过（已冻结）
- 计划基线　文件开头至本标题前，含标题前空行，UTF-8、LF，任务行复选框统一为未选。冻结正文 SHA-256 为 `68138d2a425a408a9e4cac00c37767da37457dfecacd979abca5695b4f1f32a5`。
- 本次阶段与轮次　正式完整评审 3/3，通过版 `a2db089105d97340dc92c27f71f0186637d6e303d98be01fd949eccf0e0e2270` 为独立复评起点。独立全量复评 3/3。由未参与首评的评审者先核锁定源码与接口，再对照首评结论复核修订，第三轮验证截断事件及其用例。
- 本地验收范围　M5 中间计划。§4 规定定向开发，因涉及共享 SessionStart 与 Ledger，最终实现基线升级为一次全工作区回归。
- 评审基线与覆盖　§1 的总纲、M5.3、M2 交接、Rust `58cc119`、本地 Seek `cb27b90`。§3 映射上游设计和测试、T1–T7 与 Rust 验收，T3 登记损坏状态按 Rust Schema 处理，T4 交接 M6。正式与独立复评均已完成全部适用维度和第二轮复核。
- 首评已解决 P1　P4-01 在 T4、T6、§3 区分流内错误、取消与提交失败。P4-02 在 T6、§3 按成功提交固定第 5 轮快照，覆盖积压、续作和子代理用量。P4-03 在 T5、T6、§3 明确源工作区保护、命令边界及未知任务校验顺序。
- 独立复评已解决 P1　P4-04 在 T5、§3 核对工具过滤前的 hooks、MCP 和副本外写入。P4-05 在 T6、§3 分离临时执行目录与持久会话归属，验证副本删除后仍可按项目检索。P4-06 在 T4、§3 按 `Run::interact` 核对截断错误之后仍有成功提交的事件序列，读至 EOF 后判定。已逐项静态复核。
- 未解决 P0/P1、延后 P2　无。
- 结论　具备开工条件。本轮仅静态评审，未执行实现及测试，待授权后按 §2 开工。

## 实施与行为覆盖记录

2026-12-31，分支 `feat/m5-plan4-dream-benchmark`，基于 `58cc119`。静态核对本机 Seek `cb27b90`。下表补记 §3 矩阵的落地位置，执行结果按下方验收记录为准。

| 任务 | Rust 验证位置 | 覆盖与交接 |
| --- | --- | --- |
| T1 | [dream 单测](../../../crates/arbitrate-agent/src/dream/tests.rs) | 核对双消息、思考模式、字节截断、隐私投影、首 choice、门槛和日期。用短期限和挂起的请求验证超时及取消释放。正式请求统一限制为 180 秒。 |
| T2 | [cli_dream](../../../tests/cli_dream.rs)、[memory_soul](../../../crates/arbitrate-state/tests/memory_soul.rs) | 31 份同时间会话头、坏消息与原始 11 条消息验证先限量再加载和投影。预览比较整树，显式写入后重新加载。固定日期验证 14 天晋升、30 天保留、31 天过期，覆盖自定义章节和两项预算。 |
| T3 | [dream_auto](../../../crates/arbitrate-agent/tests/dream_auto.rs)、[memory_hook](../../../crates/arbitrate-agent/tests/memory_hook.rs) | 根会话记忆 GC 后计数，验证首次、恢复、无盘、禁用、无项目、非 DeepSeek、一个空项目与一个有效项目、损坏和版本冲突、无候选及挂起请求回收。损坏计数按 §2 T3 跳过，原字节保留。 |
| T4 | [报告单测](../../../src/cli/benchmark/tests.rs)、[cli_benchmark](../../../tests/cli_benchmark.rs) | 0、5、6、50 轮，60% 临界、FIM 与累计量，文件和 stdout，流错误与取消。兼容车道由 `agent::translate` 归一化用量，报告直接取账本的 total。M6 应核对 `status`、`thresholds_met` 和退出码，截断时可出现 fail、true 和 0。后段比例使用 `cache_hit_ratio_after_turn_5`。 |
| T5 | [副本单测](../../../src/cli/benchmark/workspace.rs)、[cli_benchmark_isolation](../../../tests/cli_benchmark_isolation.rs) | 固定 HEAD 独立检出，用已有进程树管理器回收 Git 子进程。构建替身核对工作目录、Git 覆盖和构建目录。Unix 专项比较源索引、未暂存及未跟踪内容，验证 hooks、MCP、越界命令和 SIGINT。工具白名单无有效权限时沿用退出 2。 |
| T6–T7 | [session_runtime](../../../crates/arbitrate-agent/tests/session_runtime.rs)、[cli_contract](../../../tests/cli_contract.rs)、[cli_scaffold](../../../tests/cli_scaffold.rs) | 第五轮固定快照、收养子用量、失败提交重开、入口优先级与凭据。Plan 8 汇合时复核 ACP、RPC、autopilot、goal、serve 与共享 SessionStart。 |

### 开发阶段本地验收

- macOS 26.6 arm64，Rust 1.90.0。基于 `58cc11956052afc3ffd463a50b8940e7f859ecfd` 的 20 个新增或修改的 Rust 文件，未提交。按仓库相对路径排序，对各行 `路径 + NUL + 文件 SHA-256 小写十六进制 + LF` 串联计算 SHA-256，结果为 `f4c9bbf74045a773dad1718af71770336bf991336a505031cf59a3382ec51343`。
- `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`git diff --check` 通过。Clippy 和测试均复用仓库内独立 target，使用 `--config build.incremental=false`。未修改依赖、锁文件或冻结资产。
- 首轮 `cargo test --workspace --locked --no-fail-fast -- -q` 有 1 项失败。[cli_tui](../../../tests/cli_tui.rs) 的 `interactive_distill_dry_run_extracts_skills_without_writing` 对比两次可保存会话的目录，唯一差异为独立的 Dream 会话计数从 1 增到 2。仅在 DistillFixture 子进程设置 `SEEK_AUTO_DREAM=0`，保留整树快照比较和产品默认开关。该用例单独复测通过。
- 修正后再次执行同一全工作区命令，退出 0。测试摘要合计 2,244 通过、0 失败、9 忽略。其中 cli_dream 8、cli_benchmark 10、cli_benchmark_isolation 4、cli_tui 19、session_runtime 42 均通过。未放宽超时。
- T7 已完成。正式评审、独立全量复评和 Windows 测试修复后的增量评审均通过。推送前核对 `main` 仍为 `58cc119`。最终实现 `afdf129` 的本地工作区测试 2,245 通过、0 失败、9 忽略，三平台原生推送 CI 通过。详见[评审及复测](../../reviews/m5-plan4-dream-benchmark-code-review.md)与[归档](../../archive/m5-plan4-dream-benchmark/README.md)。阶段汇合由 Plan 8 验收，真实模型评测和基线采集由 M6 执行。
