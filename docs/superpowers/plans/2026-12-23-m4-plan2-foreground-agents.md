# M4 Plan 2 — 代理定义与前台运行

> 交付 `arbitrate agents list|check|create|remove` 和持久化会话内的前台 `agent` 工具。父会话可以同时委派两个独立工作树任务，收到各自的摘要、用量与保留路径，重启后可按项目和父会话查到运行记录。

## 1. 基线与边界

- 前置为 [Plan 1 归档](../../archive/m4-plan1-worktree/README.md)及合并提交 `68bd140`。执行前按[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14 核对 [M4 §2–4](../../plans/m4-orchestration.md)、[迁移表](../../MIGRATION.md)、[D01/D02/D05/D08/D10/D11/D15](../../DECISIONS.md)、[CLI 审计](../../cli-source-audit.md)、[Schema](../../m2-state-schema.md)和[移交项](../../deferred.md)。
- 以本机 `UPSTREAM-REFERENCE.local.txt` 覆盖[仓库记录](../../../UPSTREAM-REFERENCE.txt)，只静态查阅本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。缺仓库、缺锁定版本或无法确认对应源码时停止并要求补齐。§3 中包路径相对上游 `internal/`，另核对 `cmd/seek/main.go`、`docs/prd/archive/feature-subagent.md` §3、§5、G1/G2 和 `docs/prd/feature-orchestration.md` §4.2、§5。设计稿与实际接线有别时按冻结阶段契约和锁定实现划界。
- 只用 Rust 和现有依赖。保持[依赖图](../../../tests/dependency_graph.rs)、工具链、edition、冻结 Web/许可资产、协议标识及 `SEEK_*` 环境变量。全链路禁止引入或执行 Go，包括构建、脚本、fixture、测试、CI、安装和发布。命令与用户提示统一为 `arbitrate`，仅访问 `~/.arbitrate`（含显式 `SEEK_HOME` 覆盖）和项目 `.arbitrate`，不发现、解析、导入、续写或迁移旧配置与记录。仅在测试中放置旧路径诱饵。
- Plan 2 仅处理新建前台任务。Plan 3 扩展同一接口，负责 `session_id`、`run_in_background`、跟踪、孤儿恢复、通知、`/agents` 与徽章。Plan 4 负责无人值守、远端命令守卫和专用沙箱，Plan 5–6 负责调度，M5 负责 Web/SSE/ACP。不开通独立 `subagent` 命令、未接线的生命周期钩子或模板级 effort/轮数覆盖。M3 手测 TODO 保持原归属。

## 2. 执行任务与接口

下列路径相对仓库根，crate 内路径相对各自目录。T1 → T2，T3 可独立进行。T4 定义跨层契约，T5 和 T6 分别实现工具与子会话，T7 汇合存储、策略和执行器，T8 装配宿主，T9 验收。每项先从 §3 写出失败的 Rust 用例，确认失败原因，再实现并运行相关测试。接口调整同批更新所有构造点、替身与测试，保证每步可编译。

### T1 定义加载、创建与删除

- [x] 复用 `arbitrate-core/src/{agenttypes,config,paths}.rs`。提供共享映射，把 `Config.agents` 转成 `LoadOptions.config_agents`，传入规范项目目录及可选的 `Paths::user_agents()`。CLI 与会话按项目文件、用户文件、config 内置克隆、内置的优先级读取。沿用 `Set::list/get/shadowed`、来源计数、解析诊断与稳定顺序。config 只能覆盖内置的 provider/model/effort/max_turns。加载不建目录。读取前检查作用域目录及 `.md` 文件，拒绝越界链接及非常规文件并记入加载诊断，防止从旧数据目录引入定义。仅在 `agenttypes::parse` 边界校验已知字段形状。tools 可省略、为空或为行内/块列表，非空标量拒绝。其他已知字段须为标量，未知键保持容忍。错误形状不得静默变成继承。坏文件不遮蔽合法的低优先级定义。整份 config 无法读取、解析或版本不支持时不贡献覆盖，不放宽宿主既有配置校验。可加载 config 内的非法条目仍进入加载诊断。`agents` 无法定位用户根时跳过用户文件和 config，保留项目与内置层；项目创建独立可用，用户创建与删除明确报路径错误。
- [x] 在 `arbitrate-state/src/{lib,agentsmgr}.rs` 新增同步 `create`、`remove`，注入路径与作用域，返回名称和绝对路径。原始名称必须满足 `valid_name`。创建需要 description，空白 body 生成带名称和 TODO 的角色正文。按 `agentsmgr.serialize` 顺序输出 Markdown，description 的 CR/LF/TAB 换空格、前导 `[` 按标量引用，避免其他单行参数插入字段。忽略空可选项，正数才写 `max_turns`，末尾保留 LF。用完整字节重走 `agenttypes::parse`，在文件操作前拒绝非法定义。手写非正 `max_turns` 仍由解析器拒绝。定义文件不附加内部 schema 版本。
- [x] 只在用户 `agents/` 或当前项目 `.arbitrate/agents/` 发布 `<name>.md`。遵循 Schema §1 权限，验证作用域目录和链接边界，拒绝路径逃逸、目录替换和悬空目标。采用同目录独占临时文件、写全并同步、原子无覆盖发布（如同盘 hard link，失败显式报错），清理临时文件。禁止用先检查再覆盖的 rename。无 `--force`。用户创建和删除前对照项目作用域，若 `SEEK_HOME` 或路径别名使两个 agents 目录实际重合则拒绝用户操作，避免误改项目文件。删除按获胜定义的 `Origin::Builtin` 拒绝内置，允许删除用户对内置的覆盖。只移除用户目录下同名文件或链接本身，不能删除项目文件、链接目标或目录。缺失提示项目级文件由 Git 管理。

### T2 根 CLI 与输出契约

- [x] 在 `src/cli/{mod,help,subcommands/mod,subcommands/agents}.rs` 将 `agents` 从 stub 移到首参数预分发，直接入口与 `run_captured` 共用解析及 stdout/stderr 写入逻辑，阻塞 I/O 移出异步线程。无需 API key、向导、PATH 提示、TUI、会话创建、Git 探测或模型请求。沿用[命令 fixture](../../../tests/fixtures/cli-subcommands.json)的别名、flag 终止、帮助和错误流，保留 fixture 原件。
- [x] 组空参数及 `help/-h/--help` 输出组帮助至 stdout，退出 0。未知动词先写诊断与组帮助至 stderr，再经根错误返回 1。叶子帮助走 stderr 和根 flag 错误，退出 1。`list/ls`、`check` 不接受位置参数。`list` 打印数量、TYPE/ORIGIN/LANE/DESCRIPTION 表、覆盖来源，列截断阈值依次为 18/8/22/60 字节，超出阈值 n 时取不超过 n−1 字节的完整 UTF-8 前缀再加 `…`。lane 展示 inherit、provider、model 或 provider/model，追加已配置 effort 与正 max_turns。加载错误走 stderr，列表仍退出 0。
- [x] `check` 先按稳定顺序输出各来源正数计数，再检查全部 `LoadStats.errors`。逐条 `error: …` 到 stdout，根错误 `arbitrate: check: N agent definition error(s)` 到 stderr，退出 1。仅零错误时区分仅内置与全部有效并退出 0。按 M4 §2 修复上游无合法自定义项时提前成功的分支。此处检查加载与形状，最终工具名及模型路由由 T4/T8 校验。
- [x] `create/new <name>` 必须先取名称，首项 `-h` 也按缺名处理。其后解析 description/body/tools/provider/model/effort/workflow/max-turns/project 九个选项，前七个默认空、轮数 0、project false。tools 按逗号分隔、修剪丢空，拒绝多余位置参数。成功输出 `created <name> -> <path>` 和下次启动生效提示。`remove/rm` 恰好一个名称，成功输出 `removed <name> (<path>)`。错误走根诊断并退出 1。

### T3 项目索引与独立子会话

- [x] 新增 `arbitrate-state/src/subagents.rs` 并导出。复用 `Paths::{subagents_index,subagent_session_dir}` 和父启动时的规范项目键，隔离工作树不改变归属。`projects/<pid>/subagents.jsonl` 与 `projects/<pid>/sessions/<parent_sid>/subagents/<sub_sid>/transcript.jsonl` 均锚定状态根。`SEEK_SESSIONS_DIR` 只改变托管父会话存放位置。复用 `session::{generate_id_at,validate_id}`，校验父子 ID 后才能组成路径；独占创建子目录，遇碰撞有限重试，禁止覆盖已有子记录或跟随跳出项目的链接。
- [x] 定义 `Event`、`Tokens`、`Status`、`Subagent`、`ListFilter`。每行含 `schema_version=1`、`event`、完整 `sub_sid`、`ts`（UTC Unix 秒 i64）。`started` 增加 parent_sid、parent_turn（工具传 0）、type、description、可选 worktree_path；`completed` 增加 tokens（prompt、completion、cache_hit），`failed` 记录 reason，`killed` 无附加字段。索引不存 prompt、摘要正文或完整消息。前台不生成后台、续作及通知事件。
- [x] `append_event` 按项目使用稳定的相邻锁串行化多线程与多进程写入，锁文件不删除。仅向新索引或已确认属于 Rust v1 的索引追加，对无版本旧记录或不支持的版本拒绝续写并诊断，禁止截断或改写其内容。仅 LF 结束的行可见。持锁截去最后一个 LF 之后的未提交残尾（即使恰好是合法 JSON），追加完整 JSON + LF 并检查写入结果，失败回退本次残写。只读 `list_project` 缺文件返回空、无创建，每次新读；先检查版本再解码事件。空行、坏行和未知事件跳过，无版本或不支持的版本不可当 v1 解析，报告诊断并继续读取后续 v1 行，保留原完整行。真实 I/O 失败上报。`apply_event` 按文件顺序折叠，供 Plan 3 复用。`started` 只播种一次，丢弃无起点的终态。首个合法终态固定状态、结束时间、原因与计量，重复或冲突终态忽略并诊断。保留 orphaned/promoted 投影值，恢复及通知生产归 Plan 3。按父 SID 与状态联合过滤，开始时间降序、同秒保持起始文件序。仅 started 的记录重读仍为 active。
- [x] 从 `session::save_to_at` 提取子会话首次发布路径，持锁拒绝任何既有 transcript，使用原子不覆盖发布，保留根会话更新语义，遵守 D08 相邻锁与原子发布。复用 M2 v1 header 和消息行，记录子 ID、实际 model、cwd、system prompt、完整消息、已提交消息数、轮次、工具计数、用量及锁定成本。不得作为根会话创建或写入父 transcript。另提供 `last_assistant` 只读投影，先校验 Rust v1 header 与请求的子 SID，拒绝不支持的头或 ID 不符。仅扫描 committed_message_count 覆盖的消息行，略过空行、坏行与撕裂尾，不从未提交区补足坏行，取最后非空 assistant 内容，缺失或仅 header 返回空，I/O 错误上报。投影不代替 Plan 3 严格续读，也不用于 T7 选择本次执行摘要。

### T4 类型、路由与派生接口

- [x] 扩展 `arbitrate-tools/src/spawner.rs` 与 `tests/contracts.rs`。保留对象安全、Send + Sync 的 `AgentSpawner` 和异步 future，替换 M2 占位请求。传递 description、prompt、agent_type、provider、model、isolation、parent_turn，显式接收可取消的执行上下文。返回完整子 ID（未分配时空）、状态、已格式化的回包与独立诊断。预期派生失败返回结构化失败文本，参数错误和策略拒绝沿用现有工具错误通道。无反向依赖，生产 Manager 由 `arbitrate-agent` 实现。
- [x] 在 tools 内封装工作树隔离接口，由 T7 校验并占位后调用。通过父 ExecContext 走 D11 创建授权，复用 `Policy::authorize_effect` 和 `worktree::Manager::create_authorized` 在副作用前复核，permit 留在 tools 内。返回持有独占执行权的句柄，仅提供路径、分支及内部 keep 结算。发布时即在同一 Manager 排除其他清理，直到所有者结算。取消与发布竞争时等操作结束，保证创建回滚或接回成功句柄收尾，不能丢弃成功结果。
- [x] `arbitrate-tools` 提供基于同一 `Arc<agenttypes::Set>` 的模板解析及只读查询。默认 `general-purpose`，内置 `explore` 与 `plan` 强制 PlanAnalyze，工具按现有 `builtins()` 六项与父集求交。按实际获胜定义读取 body、workflow 和 tools，不能按名字给同名文件授予内置特权。文件中 tools 为空或省略均继承，任何路径都排除 `agent`、`ask_user`，深度上限 1。未知类型、非法 workflow、禁用工具名和无效定义均以 `spawn_error` 拒绝。按 `custom.go` 与编排设计 D13，文件指定的工具名在父最终注册表中有未知项时，启动按名称排序警告，派生回退到 general-purpose 的**父可用工具子集**，保留该定义的角色、路由、工作流和全部权限限制。内置及 config 克隆无需此回退，缺席的工具直接滤掉。
- [x] 先独立校验所有来源的定义自身路由，即使调用方提供完整合法覆盖也不掩盖非法定义。再将调用 provider、model **逐字段**优先、空字段由定义补齐，最后校验组合。两项都空继承实时父 Lane 和当前模型（包括其他父 provider）。显式三组仅为 `deepseek/deepseek-flash`、`glm/glm-5.3`、`opencode/deepseek-v4.1-flash`，复用 core 定价常量。只给 provider 选该默认模型，只给 model 反查所属 provider。未知名称、错配、无效定义路由以 `spawn_error` 失败。定义的 effort/max_turns 仍可保存和展示；按实际 Runner 使用实时父 effort、父 max_turns/max_tokens。
- [x] `src/cli/provider.rs` 从既有构造流程抽取具名路由装配，注入 `SessionBuilder`。DeepSeek 有父直连 client 则复用，否则按自身 key 构建。GLM/OpenCode 各用自己的 key，按既有环境/配置、命令行 base URL、默认端点顺序与 URL 校验构建。禁用自动选路兜底，不跨 provider 借 key，不为路由预先联网。可注入分路回环端点。按 `cmd/seek/main.go` 的 buildSubagentRoutes 与 M2 提供方契约，显式 `--base-url` 是 GLM/OpenCode 共用的后备端点。验收同时验证各路专属地址覆盖它、共用地址只在显式配置时生效，以及实际 Authorization 与选路一致。未配置的路由不影响父启动，选中缺 key 的合法路由在 runner 返回明确提示并记 failed，不向其他端点发请求。诊断不得泄漏凭据。

### T5 前台 agent 工具

- [x] 新增 `arbitrate-tools/src/tools/agent.rs`，经 `tools/mod.rs` 导出。实例构造时按 `Set::list` 顺序一次生成 description 和 `schema_json`，枚举与工具尾段 `Available subagent types: <逗号和空格分隔的名称>.` 同源。`subagent_type` 描述用空格连接各项 `name: description`，只对每项 description 超过 200 个 Unicode 标量的部分截短并加 `…`，用 JSON 编码转义。固定键序和文案，不含绝对路径、日期或可变全局缓存。同配置不同实例/启动、同会话多轮及文件中途变化字节稳定，不同配置并存互不影响。
- [x] 前台 schema 仅包含 description、prompt、subagent_type、isolation（none/worktree）、provider（三路）、model。前两项必填且非空，`additionalProperties=false`。按 `unmarshal_strict` 及缺字段诊断处理，空 type 默认 general-purpose，空 isolation 默认 none。未开放字段包括 session_id、run_in_background，即使组合 worktree 也必须在任何创建前拒绝。description 超过 120 字节取合法 UTF-8 前缀加 `…(truncated)`；prompt 超过 32 KiB 返回 `prompt_too_long`，未知 isolation 返回 `spawn_error`。不向模型宣传后台、续作或已失效的上游占位说明。
- [x] `is_read_only=true` 仅供父并发调度，不实现 streaming。覆写 `plan_analyze_check`，使用 pre-tool hook 改写后的最终参数和获胜定义；仅放行强制 PlanAnalyze 的类型且不允许创建隔离工作树。执行入口与 Manager 共用校验，直调不绕过，拒绝时零 Git、零子请求、零子记录。普通和 PlanExecute 下仍经 `Policy::spawn`。隔离创建走 T4 的受控入口，明确本次任务结束自动按 keep 收尾；不借父 bash/write/edit 的预批准，不把内部收尾变成 discard 授权。
- [x] 按 `wireformat.go` 输出 `[agent: completed] <headline>\n\n<body>\n\n— sub-sid: <short> · turns: N · tokens: M`。标题取第一非空行去首尾空白后最多 120 字节，正文保留原文最多 4096 字节，超长在完整字符边界切分后附 `\n…(truncated)`。short 取最后一个连字符后的非空后缀，否则保留原 ID。M 为 prompt + completion，不重复加 cache hit。失败为 `[agent: failed reason=X]`、可选空格和提示、空行及短 ID 脚注，未分配也保留空脚注。父工具结果不嵌入子历史、推理、工具明细或价格。

### T6 隔离子会话与工具所有权

- [x] 在 `arbitrate-tools/src/tools/session.rs` 从现有注册逻辑抽出子装配入口。输入为父最终可用工具、T4 筛选结果、子 cwd/能力和资源，返回可装入 `arbitrate-agent::agent::ToolSession` 的独立 `SessionTools`。按允许名正向注册及去重，保持稳定顺序。**父仅开放 agent 时子集为空**，绝不能调用空值代表全开的 `Registry::whitelist(&[])`。在 `registry.rs` 内按允许名复用已识别的 MCP 句柄，保留子 registry 的策略检查，不对外暴露绕过检查的调用入口。
- [x] 先按父 `-tools`、实际可用能力、类型过滤，再按子路由裁剪。按 `routing.go::IsDeepSeekOnlyTool`，非直连 DeepSeek 子去掉 think、fim_complete；直连子仅在父已开放时以子 client/设置重建。web_search 属独立 Search API，按 `main.go` 1560–1567 与 639 行的实际行为，父已开放且模板允许时跨路保留，以原搜索 client、子 RepeatGuard 和子成本回调重建。父禁用、无搜索能力或模板未允许均不得补回。测试父直连转 GLM/OpenCode、非直连转 DeepSeek、`SEEK_NO_WEBSEARCH` 和父白名单。
- [x] 用 child policy 构造每次 `ExecContext`。read/write/edit 共用一份子级全新 `fsobserve::Store`，重建 guard 包装和 `SessionTasks`，子 Agent、bash、write、edit 的 checkpoint 和动态 slot 均禁用。独立 plan、propose sink 与思考设置，子侧不复用会切换父工作流的 PlanBridge，缺交互审批时拒绝，取消也不清空子工作流；禁止将子提案、审批、步骤事件或会话授权写回父。沿用 `Policy::spawn` 清除 pre_approved、always_allow、父审批和破坏性回调的语义，缺审批能力时按现有策略拒绝，禁止自动放行。验证角色分析态不能通过子 plan/propose 转为执行态或退出分析态。
- [x] 继承有效 skills、记忆、bash 环境过滤和已有受信 MCP 能力，不重新发现或启动 MCP。按工具实际依赖重建绑定 cwd、可变状态或成本的实例。允许的工作树工具遵循 D11，复用 Plan 1 Manager。子 `exit_worktree` 仅限该子任务显式创建的树，父与兄弟也不能提前退出持有执行权的隔离树。每个子任务的 bash/monitor 共用该子独立作业管理器，禁止跨任务查看或终止作业。子结束只 shutdown 自有资源，禁止关闭父作业、MCP 或父 LSP。父关闭先取消并排空子任务，再关闭共享资源，修正当前 `SessionTools::shutdown` 并发关闭共享资源的时序。
- [x] `arbitrate-agent` 用 `AgentConfig::new`、空历史及子 ToolSession 构建独立 Agent，不递归启动 SessionBuilder。子绑定自己的 SID（含 OpenCode 的 `x-opencode-session`）、预算、上下文、Tracker 与 TurnSink，关闭预测，无父 checkpoint/ledger/历史。按 `sysprompt::compose_subagent` 传子 cwd、父固定日期与 MCP 段、派生时项目段及技能清单、description 和角色 body。只将本次 prompt 作为用户输入。按已授权的 hook 配置派生，保留工具前后检查，用子 cwd 和子 SID 重建 ShellRunner 与审计上下文，不扩大信任。继承已启用的记忆钩子行为，单独构建子 MemoryHook，隔离提示快照和观察队列。`memory_observe` 继承父已开放的过滤能力，不随子模型路由误删。仅在子工具可用时启动子观察队列，收尾取消并排空，不触发根会话的项目 GC 或向父队列写入，排除父专属蒸馏、UI 和收尾回调，保留 `clone_without` 排除 Plan 3 通知钩子的接点。

### T7 前台 Manager、Runner 与工作树结算

- [x] 在 `arbitrate-agent/src/subagent/` 实现 `Manager`、可替换的 `Runner` 与生产执行器，经 `lib.rs` 导出。注入时钟、记录存储、父状态读取器、类型集、路由及同会话的 T4 工作树隔离接口。同步 state I/O 通过 `spawn_blocking` 等待实际完成。T5 通过 `SessionTasks::run_async` 持有整个派生和收尾，不以丢弃 future 代替取消。桥接 `ExecContext::cancelled()`（轮次与调用两个信号），前台不脱离当前轮。Manager 维护子 ID、独立取消源与显式 kill 标志，提供 active_count、kill 和项目列表；未知 ID 报错，重复取消不重复结算。
- [x] 验证所需参数、有效类型、路由、父会话 ID 与工作流后，原子尝试预占一个名额（默认 3，可注入上限，不排队），超过上限返回 `too_many_subagents`。占位覆盖建树、启动、执行和清理，任何错误都释放。不能以两次分离的 active 数量检查和登记实现。无效参数、路由或无名额不得写入 started 或创建工作树。异步代码不跨 await 持标准库锁。
- [x] 无隔离时使用父策略 cwd。worktree 请求经授权创建自动分支、HEAD 基线；未装配、非 Git 或创建失败返回 spawn_error，绝不回退父 cwd。针对目标 cwd 用 `Policy::spawn` 继承或收紧 Preference × Workflow。领取新 SID、创建独立目录并写 started 后才允许调用 Runner。启动写失败不发模型请求、不登记伪终态。创建成功后，子策略、存储失败、启动取消等所有出口也必须进入同一收尾路径。
- [x] Runner 以空历史调用子 `Agent::prompt` 一次，允许内部多轮。消费事件直到通道关闭并等待 idle，取消时通知子控制句柄并继续排空。正常收到 AgentEnd、无 ErrorEvent 且未取消才提取摘要，只有通道关闭和 idle 不算成功。无取消信号却缺结束事件按 spawn_error 处理。只取本次最后一个无 tool calls 的 assistant 的内容，空结果失败。错误、取消或超时不从残留消息拼成功。沿用请求时限，传输层到 Runner 在字符串化前保留类型化超时原因，不匹配错误文案，不改变外部事件协议。隔离 runner panic，结果分类按上游 `runAndFinish` 顺序处理已成功的非空结果、显式 killed、父 canceled、deadline timeout、其他 spawn_error。成功先尝试保存完整 transcript 再写 completed，取消/错误写 killed 或带 reason 的 failed。每个已启动任务只有一个终态写入者。转录或终态追加失败保留真实结果并提供子 ID 诊断，不伪造可续作记录；悬挂记录恢复留给 Plan 3。
- [x] 为新子任务创建空 `Arc<Tracker>`，在第一笔用量之前调用父 `Tracker::adopt_child`。子 `TurnSink` 按实际 model 和当时 tier 逐轮记录，子工具按现有 CostSink 收费，失败和取消仍保留已完成轮。AgentEnd 的轮数/用量只用于输出与核对，不向父重复 record。父 Ledger 提交时可见子累计，恢复父仅载入锁定基线，不重复收养旧任务。验证子用量不挤占父上下文长度，价格切换不追溯改价。
- [x] 等子工具写入与进程收尾，使用独立于原轮取消的信号执行 Plan 1 `cleanup(path, "keep")`，只清理本次创建且证明安全的树。干净时不加脚注，脏树附 `— worktree: <path> (branch <branch>, N changes)`，失败附 `— worktree cleanup error: … (path=… branch=…)`，保留原成功或失败摘要。无法确认子进程已排空时保留现场并诊断。不得自动 discard、提交或删除分支。工作树提供独立 cwd，不保证 OS 写隔离。

### T8 父会话接线与生命周期

- [x] 修改 `src/cli/{headless,provider}.rs`、`arbitrate-agent/src/{session,agent}.rs` 和 `arbitrate-tools/src/tools/session.rs`。无界面 CLI 与 TUI 共用 SessionBuilder。启动一次读取定义，非致命加载诊断走现有宿主通道，不污染协议 stdout。仅创建或恢复持久化父会话时注入可信 AgentSpawner，含无 Git 的普通目录。无盘不装配 Manager、不注册 agent、不创建子记录，工作树工具保持 Plan 1 既有边界。
- [x] 为 Manager 注入宿主诊断回调，在归还结果前独立投递转录、终态写入等收尾错误，带子 ID 且每项只报一次。正常完成和等待方 drop 都可见，不依赖 `SessionTasks` 的遗弃结果报告。父关闭前排空，CLI 走 stderr，TUI 走会话诊断，不混入模型回包或 NDJSON stdout。
- [x] 用可选可信依赖在 MCP 发现和 `-tools` 白名单之前注册工具，完成筛选后 `wire()` 冻结。解决父工具与 Manager 的循环依赖，例如提前构造 Manager，完成装配后用 `OnceLock<Weak<SessionTools>>` 一次绑定最终工具来源，绑定前不执行请求；类型和 schema 在注册前可独立生成。冻结后按实际可用父名称完成 T4 校验与诊断，文件定义及 config 克隆的非法路由均给非致命警告，不能让循环强引用阻止资源释放。保持四个保留名的预注入拒绝及 MCP NoPrefix 防冒充。完整静态集合为 27，MCP 另计；无能力时 `-tools agent` 及尚未开放的 schedule_wakeup 仍在建会话、模型请求前退出 2。
- [x] 每次派生捕获一致的父状态，读取当前 active_id、skills_slot、项目段、hooks、lane/model/effort；在 `set_lane/set_model/set_effort` 及清空、分支、压缩切换时更新快照。避免回调反向锁住正在等待子任务的 Runtime。只在启动冻结 schema、日期及 MCP 段。正常取消等待子结算，父调用方被 drop 时仍能取消并回收，父 tracker 重置、资源关闭前等待托管任务完成。测试并发返回乱序时父历史仍按调用顺序配对，每条 tool_call_id 只对应一条结果。
- [x] 更新 `tests/cli_scaffold.rs`、`tests/cli_tools_whitelist.rs`、`crates/arbitrate-agent/tests/session_runtime.rs`、tools 的 contracts/registry_tools/registry_mcp 等旧占位断言与所有依赖构造器。保留无盘、未授权注册、未知名、被白名单过滤、MCP 冲突的反例；正常持久化新增正例。TUI 只复用同一会话的前台能力，不提前改变面板入口。

## 3. 行为覆盖记录

上游测试名为静态追溯锚点。下表 Rust 列是实施时必须覆盖的场景；完成后将最后一列替换为实际用例路径、结果或有依据的偏差与负责阶段。自动化全用 Rust 自造数据，独立计算预期值。

| 本地 Seek 源码或同包测试 | 任务与 Rust 验收场景 | 实施证据 |
| --- | --- | --- |
| `agenttypes/{agenttypes,loader,builtin}.go`、`agenttypes/readonly_test.go`、`config` 的 agents 段、编排 D10–D14 | T1/T4，core agenttypes/config 四层同名、内置克隆、隐藏来源、空列表、仅坏定义、只读快照、旧目录及越界文件链接不进入 CLI 或会话 schema、错误字段形状使 check 失败且不注册 | 通过（macOS arm64）。`arbitrate-core/tests/agenttypes.rs` 29 项（含高优先级坏文件不遮蔽低层、仅坏定义、越界符号链接与非常规 `.md` 拒载）及 `tests/config.rs` |
| `agentsmgr/agentsmgr_test.go` 的 TestCreate_*、TestRemove_* | T1，state agentsmgr 的 Markdown 往返、非法输入零写入、同名竞态、两作用域、用户根与项目配置目录重合时项目字节不变、越界链接、内置拒删及用户覆盖 | 通过（macOS arm64）。`arbitrate-state/tests/agentsmgr.rs` 10 项（含 8 线程竞态、`0700`/`0600`、删除用户对内置的覆盖、缺失 Git 提示、`paths=None` 报错、工具分隔符与符号链接拒绝）；Windows 原生留待 CI |
| `agentscli/agentscli_test.go` 的 TestRun_HelpAndUnknownVerb、TestList_*、TestCheck_*、TestCreate*、TestRemove_* | T2，cli_agents 真实二进制及捕获分发，覆盖别名、参数顺序、帮助流、空集、仅坏项目/用户文件、整份配置损坏与仅非法 config 项的差异、用户根不可用时项目读写及用户操作、好坏混合、错误汇总及列表退出码 | 通过（macOS arm64）。`tests/cli_agents.rs` 13 项、`src/cli/subcommands/agents.rs` `unavailable_user_root_skips_user_layers_for_inspect_and_blocks_user_writes`、`tests/cli_scaffold.rs` 8 项与 `tests/cli_subcommands_buffered.rs` 5 项 |
| `subagent/{index,list,types}_test.go` 的 TestAppendEvent_*、TestReadEvents_*、TestFold_*、TestListProject_* | T3，state subagents 固定时钟同秒排序、并发进程写入、合法 JSON 缺 LF 在后续进程追加前后均不可见、混合版本只读且拒绝续写、坏行容错、重复起点、孤立终态、冲突终态不改写结果、父与状态组合、重启、旧数据诱饵 | 通过（macOS arm64）。`arbitrate-state/tests/subagents.rs` 20 项（含 `worktree_path`、4 进程与多线程并发追加、零 v1 行拒写、首行残尾恢复与单条件过滤） |
| `subagent/transcript_test.go` TestLastAssistant、`cmd/seek/subagent_transcript_test.go` TestWriteSubagentTranscript_* | T3/T7，目录覆盖、非法 SID、独立锁、原子写、完整转录、首次写入不替换任何既有目标、读取拒绝同路径旧格式或未来版本及 SID 不符、未提交消息不可见、失败非致命、投影与执行摘要区分 | 通过（macOS arm64）。`arbitrate-state/tests/subagents.rs` 转录与 `last_assistant` 系列用例（含目录/符号链接拒写与 I/O 报错）及 `subagent::tests::transcript_and_terminal_index_failures_*` |
| `subagent/{templates,custom,routing}_test.go` 的 TestTemplate_*、TestResolveCustomType*、TestSpawn_CustomType*、TestSpawn_ConfigOverrideRoutesBuiltin、TestResolveRoute、TestIsDeepSeekOnlyTool | T4/T6，三内置与文件覆盖、未知名警告和回退、文件及 config 克隆的非法路由即使被合法覆盖也失败且无 Git/started/网络、启动警告、逐字段合并后错配、四种父子路由组合与三工具能力 | 通过（macOS arm64）。`arbitrate-tools/tests/agent_tool.rs` 14 项、`registry_tools.rs` 13 项、`arbitrate-agent/tests/subagent.rs::parent_child_routing_matrix_and_web_search_exclusions` 与 `provider::tests` 5 项 |
| `tools/agent/{agent,schema_dynamic}_test.go` 前台用例、`subagent/wireformat_test.go` TestFormatCompleted_*、TestFormatFailed_*、TestShortSid | T5，agent_tool 双实例并存、跨启动 schema 字节、转义与 200 字符边界不计类型名、严格参数、120/4096 字节与 32 KiB 边界、空 ID、拒绝未开放组合无副作用 | 通过（macOS arm64）。`arbitrate-tools/tests/agent_tool.rs` 14 项（含单独非法 `isolation`、200 标量/120 字节/4096 字节精确与跨字符边界、磁盘变更冻结不变、`format_completed`/`format_failed`/`short_sid` 全边界） |
| `permission/spawn_test.go`、`subagent/manager_test.go` TestSpawn_PolicyMonotonicTighten、子代理设计 §3.5–3.6.1 | T5/T6，权限组合、hook 改参、覆盖 explore、子工具空集、禁止递归、父读子写失败、子读子写成功、两子 guard 独立、父 checkpoint 无新增、子关闭后父 MCP 可用、提案取消不放宽工作流、钩子 cwd/SID 与父记忆快照隔离、跨路观察队列有实际投递及回收且不重跑 GC、父子和兄弟作业互访拒绝 | 通过（macOS arm64）。`arbitrate-tools/tests/{registry_tools,registry_mcp,worktree_tools}.rs` 与 `arbitrate-agent/tests/subagent.rs` 19 项（含 `pre_tool_use` 改参、`Policy::spawn` 端到端收紧、父检查点零新增、分析态 `propose`/`plan` 拒绝、`ShellRunner`/`MemoryHook`/跨路 `memory_observe` 与 `bash` 作业隔离） |
| `subagent/manager_test.go` TestSpawn_*、TestKill_*、TestList_FilterByStatus | T7，栅栏同时发四个只准三个进入，启动失败释放、取消、kill、生产 Runner 回环请求超时与普通失败区分、panic、已有末条 assistant 但缺 AgentEnd 或有错误事件不能成功、空摘要、转录和终态写失败在正常及 waiter drop 时均独立诊断、协议流干净、shutdown 排空 | 通过（macOS arm64）。`arbitrate-agent/src/subagent/mod.rs` `subagent::tests` 5 项、`arbitrate-agent/tests/{subagent,turn_timeout,session_runtime}.rs`（含重复 `kill`、panic 隔离、缺 `AgentEnd`、空/空白摘要、`on_subagent_diagnostic` 正常与 drop 单次投递及 `shutdown` 排空） |
| `cmd/seek/subagent_route_test.go` TestBuildSubagentRunner_MixedFleetCostRollup、TestBuildSubagentRunner_RouteWithoutKeyFails，子代理设计 G2 | T4/T7，回环验证专属与共享后备端点及各自 Authorization、OpenCode 子 SID 逐任务稳定且与父不同、缺 key 不回落、模型独立预算、费率与搜索费用、父恢复后不双计 | 通过（macOS arm64）。`tests/cli_subagent.rs` 8 项（含 `resumed_parent_preserves_locked_cost_and_usage_without_double_counting`）与 `arbitrate-agent/tests/subagent.rs::mixed_route_usd_costs_web_search_flat_fee_cross_tier_lock_and_partial_failure_retention` |
| `tools/agent/agent_test.go` TestTool_Execute_IsolationWorktree*、`cmd/seek/main.go` 1290–1325、1835–1901、2150–2196 | T7/T8，真实 Git 两个同轮调用交叠，子路径分支不同，一净一脏、原树不变；D11 拒绝与授权撤销无树、建树发布时取消、父与兄弟退出受阻、异常清理保留摘要、非 Git 拒绝隔离 | 通过（macOS arm64）。`tests/cli_subagent.rs` 交叠工作树、`arbitrate-tools/tests/worktree_tools.rs` 13 项、`worktree/scenarios.rs`、`subagent::tests` 清理失败与 `subagent.rs` 非 Git/取消结算用例 |
| `cmd/seek/main.go`、编排设计 §4.3 和 §5 验收 | T8，cli_subagent 回环 SSE 从父请求触发子执行再返回父摘要，检查父历史无子消息、项目索引和重启，切换父 SID/模型/技能后新任务读取最新快照且 schema 不变；无盘三目录空/已有快照、白名单与动态注册表 | 通过（macOS arm64）。`tests/cli_subagent.rs` 8 项、`tests/cli_session_nosave.rs` 12 项（含空/已有授权三目录零变更）、`tests/cli_tools_whitelist.rs`、`arbitrate-agent/tests/session_runtime.rs` 30 项（含父切换、技能热重载、`reset_for_new` 等待托管任务与 `Weak<SessionTools>` 零泄漏） |

## 4. T9 验证与交付

- [x] 新建下列目标中的 agentsmgr、subagents、agent_tool、subagent、cli_agents、cli_subagent；沿用其余现有目标。使用临时项目、隔离 home、固定时钟、可控 runner、Git 仓库、HTTP/SSE 与 MCP 本机替身。D10 同时对照 `SEEK_HOME`、`SEEK_SESSIONS_DIR`、项目 `.arbitrate`，空基线和已有授权基线均证明实际发出父请求、可用工具正常执行且目录字节不变，已有授权基线保留 hooks、MCP、OpenCode 实际进入相应分支的正例。不得调用真实模型或读取用户凭据。
- [x] 实施时执行以下检查，保留实际平台、目标、失败原因和修复后结果。测试通过后填回 §3。

```sh
cargo test -p arbitrate-core --locked --test agenttypes --test config --test paths --test cache --test budget -- -q
cargo test -p arbitrate-state --locked --test agentsmgr --test subagents --test session --test project_identity -- -q
cargo test -p arbitrate-tools --locked --test agent_tool --test contracts --test registry_tools --test registry_mcp --test plan_mode_tools --test permission --test worktree_tools -- -q
cargo test -p arbitrate-agent --locked --test subagent --test session_runtime --test dispatch --test plan_mode --test sysprompt --test turn_commit -- -q
cargo test --locked --test cli_agents --test cli_subagent --test cli_subcommands_buffered --test cli_contract --test cli_pathprompt --test cli_scaffold --test cli_tools_whitelist --test cli_session_nosave --test cli_json_ndjson --test cli_providers --test cli_tui -- -q
cargo test --locked --test dependency_graph -- -q
cargo test --locked --all-features --test dependency_graph -- -q
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

- [ ] 实施 PR 同步回写 D11/D15、Schema 的定义/子会话/索引和无盘规则、M4 §3.1–3.2 生产接线及能力边界，保留 M3 手测与后续计划归属。按[代码评审](../../workflows/code-review.md)复核。本地通过后依[集成流程](../../../AGENTS.md)验证实现 SHA 的三平台原生 CI、Linux 依赖审计与 musl 冒烟、Windows 运行中替换与重启，更新 §3 迁移行并归档。PR 检查通过后按授权合并，核对 main 同一合并提交的三平台 CI、本地同步及分支清理后再报告流程完成。

## Review Status

- **状态**为已通过（已冻结），仅限 M4 Plan 2 执行计划。
- **计划基线**为正文第 1–113 行，含末行 LF，SHA-256 为 `bdebd3a0db1aa9f6856cb1c22e1f5f6a27efed466561b737c6489a6a543f8499`。复核时排除本节、前置空行及后续执行结果，将勾选框还原为未勾选、§3 实施证据列还原为“待实施”，保留验收要求。
- **本次阶段**为用户授权的独立全量评审。**常规预算**为完整评审 2/3，首次增量评审 0/2。**后续阶段及本次实际轮次**为首次全量两轮，本次独立全量两轮，未进入增量。
- **评审基线**见 §1，总纲约束 1–14、M4 §2–4、Rust `68bd140f14c67627facf3401d2f668cffc16bd82`、本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。上游实现、同包测试、设计锚点见 §1、§3，Rust 接口见 T1–T8。
- **功能覆盖**见 §3 的 12 组映射及 T9 验收目标。仅坏定义时 check 失败、派生前先校验和工作树安全边界依 M4 §2–3。旧配置与数据兼容按总纲排除。后台、续作与后续宿主入口归属见 §1。
- **完整评审覆盖及复核**已完成。首轮核对设计、接口与依赖、状态和权限、异常与恢复、无 Go 及数据隔离、CLI 与验收。第二轮复核修正后的任务顺序、跨层调用、覆盖表和交付门禁。静态核对了相对链接、上游测试名及 T9 已有和拟建目标，实施结果待填。
- **已解决 P0/P1** 首次五组，本次新增五组 P1，无 P0。以下各项已同步 §3 并复核接口和反例。
  - **P1-01**　T1–T2 区分配置加载失败、用户根不可用和定义条目错误。依据 `agentscli.loadForCWD` 与 core `agenttypes::load`，确认项目作用域仍可独立使用。
  - **P1-02**　T4–T5、T8 明确先校验定义再合并路由及动态描述截断范围。对照 `subagent/manager.go` 的 resolveTypedDef、begin 和 `tools/agent/agent.go` 的 typeDescLine，覆盖非法定义被调用参数掩盖和长描述边界。
  - **P1-03**　T3、T7–T8 明确索引提交边界、重复终态、转录版本与 SID 校验、诊断投递。对照 D08、state 的 session 模型与 tools 的 session_tasks，覆盖残尾恢复、跨版本拒写和调用方退出。
  - **P1-04**　T4–T7 将隔离创建授权与执行期保护留在 tools。对照 D11、`worktree/mod.rs` 和 `worktree/cleanup.rs`，确认跨 crate 无需裸创建或公开 permit，取消竞争和提前清理均有归属。
  - **P1-05**　T6–T8 明确子作业、钩子、工作流和资源关闭顺序。对照 `cmd/seek/main.go` 的 buildSubagentRunner、Rust 的 monitor、ShellRunner、MemoryHook 与 PlanBridge，覆盖父子与兄弟隔离、子 SID 和取消后的权限。
  - **P1-06**　T1、T2 与 §3 约束定义读取和发布。核对 core 的 agenttypes、frontmatter 与 paths，覆盖越界链接、用户与项目目录重合以及字段形状错误导致意外继承。
  - **P1-07**　T3、T7 明确持锁首次发布与结束事件门禁。对照 state 的 session/store.rs 和 agent.rs 的异步驱动，验证已有目标不覆盖，流中断时不能从残留消息推断成功。
  - **P1-08**　T6、T9 对照 memory_hook/observe.rs 与 tools/session.rs 补齐子队列启停、跨路过滤能力及无盘正例，避免静默丢弃观察或重复触发根会话 GC。
  - **P1-09**　T4、T8 与 §3 对照上游 `cmd/seek/main.go` 的 buildSubagentRoutes 和 2164–2192 行，覆盖 config 克隆启动警告、专属地址优先与显式共享后备地址的分路凭据校验。
  - **P1-10**　T7 与 §3 对照 agent/turn.rs 和上游 runAndFinish，防止传输错误转文本时丢失超时分类，补生产 Runner 回环反例。
- **未解决 P0/P1** 无。**延后 P2** 无。
- **最终开工结论**为具备开工条件，实施须另获授权。
