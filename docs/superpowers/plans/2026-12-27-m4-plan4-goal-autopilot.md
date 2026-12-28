# M4 Plan 4 — 目标循环与无人值守

交付 `arbitrate goal run "<condition>"`、交互式 `/goal` 和 `arbitrate autopilot run "<goal>"`。前两者在同一会话追加工作轮，后者拆分任务并在独立 Git 工作树中并行执行，留下本地提交或现场供审阅。

## 1. 基线与边界

- 前置为 [Plan 3 归档](../../archive/m4-plan3-background-resume-tui/README.md)（PR #30，合并 `7d1b726`）。Rust 基线 `2d6aa02` 含 PR #31 的验证流程。遵循[总纲](../../seek-rust-rewrite-plan.md)约束 1–14、[M4 §2–4](../../plans/m4-orchestration.md)、[M3 §3.3](../../plans/m3-tui.md#33-核心跨层-trait-与模块接口)、[迁移表](../../MIGRATION.md)、[D02/D05/D08/D10/D11/D13/D15](../../DECISIONS.md)、[CLI 审计](../../cli-source-audit.md)和 [Schema §2/§9/§11](../../m2-state-schema.md)。
- 按本机 `UPSTREAM-REFERENCE.local.txt` 优先、[仓库记录](../../../UPSTREAM-REFERENCE.txt)兜底核对本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。缺路径、仓库或锁定提交即停止，请开发者补齐。上游仅静态查阅，§3 包路径相对其 `internal/`，另读 `cmd/seek/main.go`、`docs/prd/archive/feature-{goal,autopilot}.md` 与 `docs/prd/feature-orchestration.md`。设计与接线差异按已确认契约及下文裁定。
- 沿用固定 Rust 工具链、edition、现有 crate 和[依赖方向](../../../tests/dependency_graph.rs)。全链路不引入 Go 代码、环境、构建或测试，不采集其运行输出。使用 `arbitrate` 命令及 `~/.arbitrate`、项目 `.arbitrate`，保留 `SEEK_*` 显式覆盖与协议标识。禁止发现、兼容、导入或迁移旧配置和记录。冻结资产、既有非 Go 脚本及无关 fixture 不动。
- 本计划产出通知事件及可注入的交付接口。调度存储和唤醒由 Plan 5 负责，cron 子进程参数、自动 tick、防递归、Webhook、飞书和交互耗时门控由 Plan 6 接线。ACP 使用守卫、Web/SSE 和语音归 M5。保留 [M3 手测 TODO](../../deferred.md#m3-收口核对)。不新增目标配置项、专用裁判模型、自动合并或远程发布能力。

## 2. 实施任务

路径相对仓库根，crate 简称对应 `crates/arbitrate-*`。T1 → T2 建立目标循环，T3 → T4 → T5 建立多任务执行，T6 依赖 T2 和 T5。T7 负责账本，T8 依赖 T2 和 T7，T9 收口。每项先写 §3 指定的 Rust 失败用例，核对失败原因后实现并复测。下方新增文件和接口均为拟建，测试目标与完成证据分列。

### T1 目标驱动与续轮文本

- [x] 在 `agent/src/lib.rs` 导出 `goal`，新增 `goal/mod.rs`。以可注入的异步 `Worker`、`Judge` 和现有取消信号驱动 `Driver`。定义 `Caps`、`TurnResult{text,tool_calls,tokens}`、`Verdict{met,reason,hint}`、`TurnLog`、`Report{condition,met,stop,turns,tokens,reason,trace}`。轮次和停滞上限非正值分别取 25 和 3，token 预算和总时限默认关闭。CLI 单独设总时限 30 分钟，不改内部 agent 的 `-max-turns`。
- [x] 第一次原样提交条件。后续仅追加一条用户消息，逐行拼接 `The goal is NOT yet met: <condition>`、非空时的 `Why not: <reason>` 和 `Next step: <hint>`、末行 `Keep working toward the goal.`。CLI 与 TUI 复用同一函数。裁判失败按未达标、`judge error: <错误>`、空 hint 处理。每个已裁决的工作轮累计一次、记录 trace 并调用一次进度回调。
- [x] CLI 判定顺序为 `met` → 正预算且累计 ≥ 预算的 `token_budget` → 连续零工具的 `stalled` → 循环耗尽的 `max_turns`。任一有工具轮清空停滞计数。前三者取该轮理由，耗尽不虚构理由。工作错误以 `error` 报告当前轮和首错，不为失败轮计费到报告或调用裁判。进入工作轮前、工作失败时区分外部 `canceled` 和全局 `timeout`，保留已完成轮数。子取消信号贯穿工作与裁判，收尾后释放定时器。按 `goal.go::Run` 在裁判阶段收到的取消先按裁判错误记录，若该轮未命中停止条件则在下一轮入口返回取消或超时；同时命中末轮上限时保留 `max_turns`，不得额外提交。以上七类均返回报告。
- [x] 定向运行 `cargo test --locked -p arbitrate-agent --test goal -- -q`，覆盖 §3 G1。

### T2 真实工作轮与独立模型请求

- [x] 新增 `agent/src/goal/{worker,judge}.rs`。一次 `Agent::prompt` 对应一轮，保留同一 agent、历史和工具上下文。排空事件至关闭并 `wait_idle`，取最后一个非空 assistant `MessageEnd`，只累加各 `TurnEnd` 的工具次数与 `usage.total_tokens`。忽略工具消息和重复的 `AgentEnd` 汇总。记住首个 `ErrorEvent`，即便取消也须释放生产者。区分单轮请求失败和总时限。保留显式 `-auto-continue` 的内部轮行为。
- [x] 通过 `arbitrate_deepseek::Client::chat` 发独立非流式请求，沿用 `agent/src/suggester.rs` 的取消桥接。裁判用装配时会话模型，仅传 `judge.go` 的系统规则和条件、本轮工具次数、去首尾空白的工作文本，空文本用上游占位。取第一项 choice，截首个 `{` 至末个 `}`，容忍围栏和说明文字。缺失或 null 字段按 false/空串，裁剪 reason、hint，空 choices、无对象、类型错误、畸形 JSON 均报裁判错误。
- [x] 请求不带工作历史、工具或续轮预测，裁决不写入历史或主账本，不计入工作预算。目标活动期间抑制下一轮预测、过期回写及 `agent/turn.rs` 中旧预测的临时校准，仅作用于目标运行。用 T1 定向命令复测 §3 G2 与 G1，捕获工作请求核对已提交前缀和工具声明字节。

### T3 拆分、并行与有序报告

- [x] 导出 `agent/src/autopilot/{mod,decompose,report}.rs`。拆分器按 `decompose.go` 的系统规则（含任务上限）和原目标发一次独立 Chat。取首 choice 的首个 `[` 到最后一个 `]`，容忍围栏与散文。按 `title/prompt` 字符串解析、去空白、丢空 prompt，空标题取 prompt 第一行前 60 字节，按可用项连续编号 `task-1` 起。缺失或 null 字段按空值处理，null 项按空 prompt 丢弃。缺 choice、无数组、类型错误或解码失败返回拆分错误。标题及报告目标截断退到合法 UTF-8 边界。
- [x] 注入 `Decomposer`、`Fleet`。任务和并发上限各自默认 8，解析后和驱动入口双重截断。CLI 30 分钟总时限从拆分开始，到期立即停止准入并发出取消。已启动的 Git 操作结果确认、回滚、终态写入与资源回收沿用各自的有界收尾。按输入下标存放结果，使用有界并行和可回收任务句柄，单项失败或 panic 仅标该项失败。取消传给在途调用，待运行项不再创建工作树，按原位返回失败，显式等待每个前台任务完成并收齐结果，不能通过丢弃 future 或 abort 结束。`Manager::shutdown` 等待后台排空，无法替代前台 join。拆分阶段失败直接报错，空清单返回空报告。
- [x] `Outcome` 保留任务、状态、原始摘要、路径、短 SHA、文件/增删行、tokens 与估算美元成本。按任务顺序累计 done/failed、总 token 和总估价。按 `report.go` 输出首行（目标超过 60 字节加省略号，零失败省略失败段）及各行 ✓/✗、标题、可选提交/路径和 `Δ…f +…/-… · …tok · …`。沿用 core 的 `format_cost`，不打印内部失败摘要。仅全败且非空发 `autopilot.failed`，部分成功、全成功和空报告均发 `autopilot.completed`。
- [x] 定向运行 `cargo test --locked -p arbitrate-agent --test autopilot -- -q`，覆盖 §3 A1。

### T4 无人值守的权限与隔离

- [x] 新增 `agent/src/autopilot/guard.rs`。复用现有 regex 和 `tools/src/tools/bash.rs` 的 `BashOptions.command_guard`。依 `guard.go` 顺序、ASCII 词边界及空白、大小写和拒绝理由匹配 `git push`、`git remote add|set-url|rename|remove|set-head`、`gh {pr,repo,release} {create,merge,close,edit,delete,ready}` 与 `gh api`。覆盖复合命令和后台启动，命中时零进程。允许表外的本地操作及只读命令。此守卫只涵盖列举模式，不承诺完整网络隔离。
- [x] 在 `agent/src/session.rs` 的 SessionBuilder 区分普通、goal 主工具与 autopilot 子工具选项。注意现状将 `self.bash` 克隆到子 runner。goal 只给主 bash 加守卫，autopilot 在 `subagent/runner.rs` 给子 bash 加守卫和沙箱；交互 `/goal` 不提权、不套用 CLI 防护。保留环境白名单、取消、子 checkpoint 禁用及独立工具实例。
- [x] autopilot 子任务必须有已验证的工作树，按每个 Job 的子策略 cwd 构造 `sandbox::Options.writable_dirs`。macOS 限写并禁网，Linux 显式 `allow_network=true` 使用 Landlock 写隔离，Windows 原样启动并如实说明能力。保留现有平台临时目录例外及不支持时的 D13 行为，不把隔离失败变成在主树执行。
- [x] 按无人值守 PRD D2 和 M4 §3.2 在 `tools/src/permission.rs` 仅为 autopilot 子策略收紧文件写入。复用 `PreparedTarget::within_cwd` 和落写前的物理路径复核，拒绝 write/edit 经绝对路径、父目录或符号链接写出工作树。单靠 Yolo 和相对路径解析无法保证这一点。普通策略语义不变，保留 D11 的工作流优先、子权限与工具集合只能收紧。按 D2 在 autopilot 子工具交集中排除可额外切换工作树或写共享技能、记忆的内置工具，禁用该子任务的共享记忆写回。保留宿主计费、审计、转录与索引。受信任 hooks/MCP 仍服从现有信任边界，不宣称由 bash 沙箱覆盖。宿主本地 Git 取证独立于子 bash。
- [x] 运行 `cargo test --locked -p arbitrate-tools --lib permission -- -q` 及 §3 A2 的 guard 用例。接入 T5/T6 后以真实工具路径复核守卫和平台分支。

### T5 生产 Fleet 与本地提交

- [x] 新增 `agent/src/autopilot/fleet.rs`。在 `subagent/mod.rs` 从 `delegate/start_sync/finish_sync` 抽出内部前台执行路径，复用真实父 policy 的 `ExecContext`、模板解析、父 ID、容量、锁、索引、转录、取消和计费。每项为 `general-purpose`，description 取标题，prompt 取任务正文，无后台、无续作、无显式路由覆盖。走 Plan 2 的定义路由和工具交集，保持独立 observer、RepeatGuard 和子会话。禁止借公开工具参数选择保留模式或传入任意外部路径。
- [x] 复用 `tools/src/tools/worktree.rs` 的 `IsolationWorktree::create`，一项一棵自动分支工作树，不可用即单项失败。新增内部结果，包含状态、原始摘要、诊断、成功 token 桶、工作树句柄和是否确认停止。由 manager 的运行结果直接提供证据，不解析 `SpawnResult.output`，不靠重读索引。普通 `agent` 仍走 `settle`。Fleet 持有 owner 到子执行器、提交及取证结束，已确认停止后释放 owner 并保留现场和登记，含干净、无变化、错误与取消的树。无法确认子工具或进程退出时跳过自动提交，保留 owner 到会话收尾，报告路径及诊断。
- [x] 仅成功、确认已停且未取消时，在 `tools/src/worktree/` 复用 Git runner、归属及危险配置校验，禁用 hooks、外部 diff 与 textconv，直接传参、限时、传播取消并回收进程。执行 `git add -A`、`git diff --cached --quiet`（仅退出 1 继续）、`git commit -q -m "autopilot: <title>"`、`git rev-parse --short HEAD`、`git show --numstat --format= <sha>`。记录提交前的登记分支和 HEAD，在启动 commit 前最后复核取消，已取消则不启动。进入提交后在 owner 保护下独立限时等待，复查同一登记分支的 HEAD 及新提交，保留已落地的证据，不在取消返回后继续提交。无暂存变化（含模型已提交）无 SHA。提交失败不改任务状态，不回滚用户现场。统计失败为零，保留已取得的 SHA。三列不足跳过，二进制和重命名各计一个文件，非数值或负数计零，支持 CRLF。禁止主动 push、建 PR、合并或清理工作树。
- [x] 沿用 `fleet.go::tokenCost`，使用传给 Fleet 的模型、结果时刻的 `current_tier` 和 `pricing::cost`，报告 token 为 prompt + completion，miss 为 max(prompt − hit, 0)。空模型估价零。失败项 token、成本和自动提交证据为零。报告估算和子代理实际模型按轮计费分开，既有 `Tracker::adopt_child` 只执行一次。
- [x] 以 T3 命令覆盖 §3 A2–A3，再运行 `cargo test --locked -p arbitrate-agent --test subagent -- -q` 与 `cargo test --locked -p arbitrate-tools --test worktree_tools -- -q`，回归普通前后台派生、取消与干净树回收。

### T6 根 CLI 与通知边界

- [x] 在 `src/cli/{args,mod,headless,help,pathprompt}.rs` 保留 `FlagParser.positional` 到 `Flags`。分发和交互判定共用已解析的首个位置参数。保留预分发、帮助预扫、全局 flag 解析、互斥校验、版本/升级/安装、主题和列表的既有顺序。两入口先于普通打印和 TUI 路由，前置 flag 生效；只有第二个位置参数为 `run` 才用空格拼接其余文本并 trim。动词后普通 flag 作为文本，`-h` 等仍按全局帮助预扫及 `--` 边界。保留仅原始首参数为 acp 时的 ACP 占位，更新 `tests/cli_scaffold.rs` 的旧占位断言和产品帮助。
- [x] 新增 `src/cli/unattended.rs`，复用 `run_with/execute`、provider、会话和信号收尾。无论 TTY 与否，都不进向导、PATH 提示、TUI、交互信任询问、stdin 读取、普通空 prompt 和 vision 路由。保留 provider 构造错误（含默认 DeepSeek 缺 key）。有效端点的匿名 compatible 仍可构造，随后按非 DeepSeek 校验。在 provider 构造后、`Refresh::start` 和会话创建前先验非空条件/目标，再验当前实际为 DeepSeek。仅 autopilot 再验有盘要求、可用 Git 工作目录和启动后父会话、子代理及工作树管理器，全部满足才请求拆分。不得借子路由中的备用 key 通过校验。按 [CLI fixture](../../../tests/fixtures/cli-subcommands.json) 在拆分前用只读 Git 探针拒绝非 Git 目录。上游 manager 可延迟至建树才失败，Rust 的 manager 存在也不足以证明 Git 可用。
- [x] 两入口以 `Preference::Yolo` 初始化运行策略，不绕开 `PlanAnalyze` 和信任校验。按 M4 §3.3 修正 autopilot 上游未启用 Yolo 和默认并发 3 的装配，专用 `max_subagents` 至少为该次 MaxConcurrent，普通会话不变。临时提权仅影响运行策略。创建头、`Ledger::commit` 和设置同步写入用户原有的 yolo 值（显式 flag 或已恢复值），不得把临时策略产生的 `Turn.yolo` 落盘后等退出再修正。按 `main.go:1168–1185,1250–1253,1952–1958`，goal 裁判、autopilot 拆分及报告用装配时的有效模型，依次取前置非空显式值、恢复的非空会话模型、provider 默认模型。子代理沿用有效父会话和模板路由。
- [x] goal 支持内存运行，有盘每个内部工作轮沿 `Ledger::commit` 提交消息、计数和锁定成本，不额外写 CLI 条件为交互恢复目标。autopilot 拒绝 `--no-save`。保留 Plan 3 有盘启动恢复和取消复核，成功、错误和取消均排空已启动任务、执行 `runtime.shutdown`、输出诊断并结束 refresh。无盘跳过启动 GC 及 D10 所列状态目录的写入，工作区中用户请求的工具操作仍受策略约束。
- [x] 严格按 `main.go::runGoal/runAutopilot` 分流。stderr 输出启动与 goal 每轮进度（轮次、工具次数、✓/…、理由）。stdout 输出 `goal met|stopped (<stop>) — N turn(s), T tok` 和可选的缩进理由，或完整 Fleet 报告，结尾一个换行。已形成报告退出 0，包括 worker error、受控停止及任务全败。usage、provider、会话错误和拆分失败走 `arbitrate:` stderr、退出 1，无报告。保留解析错误及 `-tools` 未知工具专用诊断（stderr、退出 2）。
- [x] 在 agent 定义不依赖 TUI 的通知值（event、title、body），根宿主提供可选异步回调。goal 使用 `goal.completed` 或 `goal.stopped`，标题使用产品名、状态和条件，正文含停止原因、轮次、token、理由。autopilot 标题为 `autopilot: N/M done`，正文与报告一致。仅形成报告时派发一次，缺回调或交付失败不改变结果。Plan 6 复用此契约并扩展 TUI `SessionNotifier`。
- [x] 运行 `cargo test --locked --test cli_unattended --test cli_scaffold --test cli_pathprompt --test cli_session_nosave -- -q`，覆盖 §3 C1–C2。

### T7 会话目标的存取和恢复

- [x] 在 `agent/src/session.rs` 的 `SessionRuntime`、`Ledger` 提供当前目标快照和按会话身份串行写入/清除。复用 `state/src/session/{model,store}.rs` 的 v1 `goal`，非空保存完整条件，缺省为空，清空省略。只在内存记录代次、轮次和计时。初始化从 `prior` 取值，覆盖 `Storage::Save` 和 `Memory(Some(...))`。无盘读写仅作用于内存。
- [x] 使用当前 D08 独占 writer 和账本提交锁，在阻塞执行器中复核会话、写请求顺序、账本健康和已提交前缀，再 `update_metadata` 与 `save_atomic_at`。禁止重开同一 writer 或把失败轮的尾部提升为已提交。失败恢复可回滚状态并显式报错，无法确认提交时要求重开。启动持久化失败不得发起工作轮。清除失败仍停止自动运行，提示磁盘目标可能保留。将留档条件与活动标志分开，允许 `/goal clear` 重试清理留档，覆盖裁判不可用时未激活的记录。串行处理启动与随后的清除，不能只丢弃晚到回执而留下旧头。目标头写入至回执消费期间串行化会话切换（含压缩），切换在途也不并发启动新目标；允许 Esc/清除排队。
- [x] 退出保留未完成条件，显式清除、取消、正常达成或触限立即清空当前会话头的目标字段。新会话和独立分支沿用空目标，原父头保留；同一逻辑会话的 `/compact` 将有效条件随摘要一起提交到新头。切换成功使旧代次失效，失败保留原状态。压缩时跨 `update.rs` 的模型重建移交活动条件、计数、起时和待判工作轮；无盘即使 ID 不变也更新代次。切换期间暂存裁决，成功后旧裁决作废，若有待判轮则只用原完整工作文本及工具数重判一次；失败则恢复原请求或处理暂存结果一次。不得把摘要当作工作轮或重复提交首轮。保持普通会话、既有 `Session::fork`、子代理转录和 Plan 3 后台排空语义。
- [x] 运行 `cargo test --locked -p arbitrate-state --test session -- -q`、`cargo test --locked -p arbitrate-agent --test session_runtime -- -q`，覆盖 §3 S1。

### T8 TUI 命令、裁决和恢复接线

- [x] 在 `tui/src/{ports,model,msg,run}.rs` 扩展 `M4Slots.goal` 的 `GoalPanelProvider`，由 `src/cli/{tui_host,tui_session}.rs` 实现。提供状态快照、异步持久化/清除、可取消的独立裁判请求，使用 `Startup.resume_goal` 传递恢复条件。模型拥有活动目标、代次、完成轮数、停滞计数、起始时间、该轮工具基数和完整助手文本。磁盘和网络均由 Effect 驱动，状态栏只读快照，禁止持有宿主锁等待网络。
- [x] 更新 `commands.rs`、`interaction.rs`、`statusbar.rs` 和键位处理。`/goal` 返回空闲用法或条件（截至 50）、轮数/上限、秒级经过时间。徽章 `🎯 goal N/M`。去首尾空白后精确识别 `clear`，无活动且无留档时明确提示。无裁判或正在执行工作轮时拒绝启动。新目标重置计数，提示条件（截至 70）和停止方式，收到 T7 成功回执后经消息提交原始条件一次，不丢失流状态。恢复仅在具备裁判时重挂非空条件，历史为空也有效，提示（截至 60）后按新计数发起一次。缺裁判不误发请求或擦除记录。
- [x] 在 `agent_stream.rs`、`update.rs` 和运行驱动按完整工作轮捕获末条助手消息和工具数，避免用已刷出的渲染片段或跨轮累计数。保持现有 deferred、steer 和队列优先级，只有自然收尾、同步成功且未被接管的轮次递增，显示 `goal turn N done — judging…` 后异步裁决。工作或持久化失败显示错误并停止自动派发。裁判错误沿用 T1。遵循 `tui/goal.go` 的达成 → 25 轮上限 → 连续 3 轮零工具顺序，停止行含原因，未停止仅追加共享续轮文本。交互不套用 CLI 30 分钟限制。
- [x] 以会话 ID、目标代次、工作轮版本和请求 ID 校验启动回执、裁决和续轮消息。新目标（即使文本相同）、人工提交、清除、切换、退出均使旧请求失效。允许用户在裁决中接管，之后仅裁决新工作轮。按现有键位/模态优先级，Esc 在启动、工作和等待裁决阶段都能停止目标，取消相应任务，工作轮排空后清空目标字段。活动期间取消已排队预测并拒绝过期结果，关闭等待已发起的头写入。若 Esc 后未到 Idle 即退出，排空后仍须执行并等待已接受的清除，普通退出不等同显式取消目标。
- [x] 运行 `cargo test --locked -p arbitrate-tui --test goal --test commands --test contracts --test status -- -q` 和 `cargo test --locked --test cli_tui --test tui_session -- -q`，覆盖 §3 U1–U2。

### T9 文档与交付

- [x] 实施 PR 内同步回写 [M3 §3.3](../../plans/m3-tui.md#33-核心跨层-trait-与模块接口) 的目标接口、[M4 §3](../../plans/m4-orchestration.md) 的车道、子策略与通知边界、[Schema](../../m2-state-schema.md) 的目标持久化和恢复语义。核实指令帮助和 CLI 审计中的产品映射。涉及权限契约时同步 D11/D13。保留 Plan 5–6 和 M5 的交接说明，不提前签收。
- [x] 按 §4 验收，只在 §3 结果列和[代码评审记录](../../workflows/code-review.md)登记实测平台、用例、失败处理和可复用证据。

## 3. 行为覆盖记录

`*` 覆盖对应测试族。Rust 用例名为实施目标，最终按实际名称和结果补记。上游只提供场景和设计依据，断言由规格构造。按 M4 §3.3，交互清除立即写盘并按代次拒绝迟到裁决，补足上游只清内存及仅凭 active/streaming 过滤的不足。按 PRD D2 收紧 autopilot 子写入，按 CLI 契约提前拒绝非 Git 目录。`goal.judge_model`、额外的任务/预算 flag、独立报告文件等未接线设想不在本计划。

| ID 与本地上游锚点 | 任务及 Rust 验收场景 | 结果 |
| --- | --- | --- |
| G1 · `goal/goal_test.go` TestRun_*、TestCaps_Defaults | T1，agent/tests/goal.rs 的 `driver_stop_order_and_trace`、`driver_cancel_and_timeout`。首轮达成、携带理由/提示、无提示、预算 250 每轮 100 在第三轮累计 300、达成优先、工具重置停滞、同轮停滞与耗尽、工作失败、裁判失败、预取消/途中取消、末轮裁判期取消、超时和回调次数。 | macOS arm64 通过，`goal` 的停止顺序、轨迹、超时与取消。 |
| G2 · `goal/{agentworker,judge}_test.go`、目标 PRD §2、§6 | T2，`agent_worker_drains_and_counts`、`judge_roundtrip_and_prefix`。多内部轮、工具与空消息、首错排空、无错误事件的取消、真实回环请求仅两条消息、占位文本、JSON 宽容和错误表。捕获两次工作请求，比较已有前缀、无裁判消息、无额外预测。 | macOS arm64 通过，`agent_worker_*`、`judge_*`，回环请求与工具声明前缀已核对。 |
| A1 · `autopilot/{decompose,autopilot,report}_test.go` | T3，agent/tests/autopilot.rs 的 `decompose_roundtrip`、`parallel_order_and_limits`、`report_evidence`。空/超量/无效任务、标题回退和多字节截断、缺 choices、乱序完成、并发峰值、分解错误、局部失败、panic、超时和取消。固定事件、标题、逐行正文和总量。 | macOS arm64 通过，`autopilot` 7 项。按本地 `report.go` 与 `TestReport_BodyEvidence` 在短 SHA 和路径前各留两个空格。 |
| A2 · `autopilot/{guard,guard_lane}_test.go`、无人值守 PRD D2、`main.go:616–665` | T4–T6，`guard_command_table`、`unattended_tool_boundaries`。用替身确认命中拒绝无进程、字符串守卫放行本地 Git 和只读查询。放行不扩大 OS 沙箱可写目录。两个子树同名文件不串写，主树字节不变，绝对路径与链接外写失败，默认工具集不提供额外工作树、用户技能安装或共享记忆写入。核对实际子 bash 参数及平台能力，外写探针避开系统放行的临时根。Linux 真执行用 `tests/sandbox_trampoline.rs` 对产品二进制验证，回环模型宿主内只核对参数和拒绝路径，避免将测试进程当成 trampoline。 | macOS arm64 通过，含真实子 Bash 工作树写入、绝对路径及链接越界拒绝、回环禁网与守卫用例。Linux 与 Windows 原生验证待 CI。 |
| A3 · `autopilot/fleet_test.go`、编排 PRD §4、Plan 1–3 | T5，`fleet_keeps_trees_and_prices_tokens`。临时 Git 仓库覆盖成功有改动、无改动、已自行提交、提交失败、无隔离、任务失败、取消、干净树保留和 owner 释放。检查短 SHA、二进制/重命名/坏列、命中大于 prompt、空模型、锁定总成本无二次记账。在执行中取消并核对终态索引、无遗留进程、无迟到提交和现场仍可读。分别覆盖 commit 前取消、引用更新后取消与取证。 | macOS arm64 通过，`autopilot_fleet` 7 项、`worktree_tools` 13 项。含真实 Bash 取消和进程退出、Git 冲突保护、并发建树及计费分桶验证。 |
| C1 · `cmd/seek/main.go:1454–1483,1825–1958,2290–2305,2999–3027,3556–3594`、CLI 审计 J14 和位置入口 fixture | T6，tests/cli_unattended.rs 的 `lanes_route_and_validate`。两入口的前后置参数、help、冲突和快捷命令、TTY 及关闭 stdin、默认缺 key、匿名 compatible、非 DeepSeek、空目标、未知工具、无盘、非 Git。分别断言 stdout、stderr、退出码，非 DeepSeek 使用 OpenCode 目录回环探针验证拒绝前无模型与目录刷新请求。 | macOS arm64 通过，`lanes_*`、`cli_scaffold`、`cli_pathprompt`。 |
| C2 · 同上及 `session` 账本、D10、D11 | T4–T6，`goal_persists_only_worker_turns`、`autopilot_runs_eight_children`。回环模型配临时 Git，屏障证明确有 8 项同时进入执行，普通并发上限仍为 3，策略受限时不越权。覆盖显式与恢复模型优先级、首轮落盘后中断并恢复仍为原权限、全败/空/局部成功、通知替身失败和退出排空。无盘对空目录、已存在数据两基线快照 `$SEEK_HOME`、`$SEEK_SESSIONS_DIR`、项目 `.arbitrate`，断言真实执行和三处字节不变，旧路径诱饵不被读取。 | macOS arm64 通过，`cli_unattended` 11 项含测试宿主及 `cli_session_nosave` 13 项。含裁判等待时中断、普通权限恢复、单次通知和 8 路并行。 |
| S1 · `session/session_test.go` TestSaveLoad_PreservesGoal、`tui/model.go`、`cmd/seek/main.go:2450–2462` | T7，`goal_header_roundtrip`、`goal_switch_and_write_failure`。空头兼容、清除省略、保存失败、失败前缀保护、切换成功/失败、无盘恢复不回写、有盘重启、父子头边界。 | macOS arm64 通过，`session` 26 项、`session_runtime` 37 项，含失败回滚与未提交尾段保护。 |
| U1 · `tui/goal_test.go` TestCmdGoal_*、TestHandleGoalVerdict_*、TestGoalJudgeCmd_*、TestStatusBar_* | T8，tui/tests/goal.rs 的 `goal_commands_and_caps`、`goal_stale_verdict`。虚拟时间核对状态、上限和停滞同时发生、裁判出错、清除/替换、同名目标及人工轮结束后旧裁决到达。 | macOS arm64 通过，TUI `goal`、`commands`、`contracts` 和 `status` 共 41 项。单独验证工具轮重置停滞计数、连续 3 轮无工具时停止及清空目标。 |
| U2 · `tui/goal_test.go` TestResumeGoal_*、TestUpdate_GoalStartSubmits、`chunk_test.go`、`update_agent.go` | T7–T8，`resume_goal_once`、`goal_cancel_during_judge`。脚本宿主验证分块输出后仍取完整文本、队列接管、无预测、Esc 三阶段、延迟写回、清除失败后重试、清除后重启不重挂、缺裁判、在途头写入及裁决遇有盘/无盘压缩与失败回滚、Esc 后立即退出再恢复、关闭无悬挂请求。 | macOS arm64 通过，`cli_tui` 18 项、`tui_session` 8 项、TUI `goal` 13 项。含清除延迟时人工消息先于切换、压缩交接、分支发布前后取消和 Esc 后立即退出。 |

## 4. 整体验收

- [x] 测试仅用 Rust 合成数据、临时项目和 Git 身份、回环服务、假时钟、取消信号和并发屏障。禁止真实模型、凭据、推送或用户目录副作用。检查未改变冻结资产、Cargo 依赖及无关工具行为。
- [x] 上述目标随默认工作区测试覆盖。最终基线集中执行 `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo test --workspace --locked -- -q`。另跑 `cargo test --locked --all-features --test dependency_graph -- -q`。按 [AGENTS.md](../../../AGENTS.md#验证) 复用输入一致且证据完整的结果，修复后重跑受影响的检查和跨模块调用方。不得用定向通过替代最终工作区及专项门禁。
- [ ] 三平台原生 CI 分别核对沙箱、Git 及路径行为。Linux 验证 Landlock 写隔离和不支持时的明确失败、依赖审计与 musl，macOS 验证限写和禁网，Windows 验证降级和原生升级。没有对应能力的执行环境单列实际结果。交叉检查不替代原生验证。按 [集成流程](../../../AGENTS.md#github-集成流程) 核对实现 SHA、归档和 PR 的适用检查。

## Review Status

- **状态**为已通过（已冻结）。冻结范围为 §1–§4，排除本节。首次冻结时所有任务未勾选，§3 结果均为“待执行”。核对时将进度和实测结果还原为该初值，正文首尾去空白后加一个 LF，UTF-8 SHA-256 为 `03c13e900d273154ad3e61cbb0c950c1cb933858aee1a27933468fc2977230ec`。
- **本次阶段及预算**为完整评审 2/3，首次增量 0/2。首次评审后依用户指令另做独立完整复评 2/3，复评前核验原基线 `f6dea236…7d31`，修正并重新冻结。按 [V1.3](../../workflows/plan-review.md) 完成首轮核对、集中修正和第二轮全维度复核，复查修正后的接口和验收映射。
- **评审基线**为 §1 所列契约、Rust `2d6aa0278c81504b39e95541bf473566f02ba75c` 和本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。功能映射、偏差依据与交接范围见 §1、§3。静态核对 9 项任务、10 组场景、关键源码入口、测试目标、链接和专项要求。实施验证尚未执行。
- **已解决 P1**，下列修正均已核对任务与验收场景。
  - `M4-4-P01`（T1/T8、G1/U1）按 `goal/goal.go` 与 `tui/goal.go` 分开规定停滞和轮次上限的顺序，并覆盖末轮裁判期间取消。
  - `M4-4-P02`（T3–T5、A2/A3）核对 `subagent/mod.rs` 的前台完成路径与后台排空边界，补齐取消后等待、工作树所有权、子写入限制和成功取证条件。
  - `M4-4-P03`（T6、C1/C2）按 CLI 入口、`catalog.rs` 与 `main.go` 的恢复顺序，明确校验先于目录刷新、非 Git 提前失败和恢复模型优先级。
  - `M4-4-P04`（T6、C2）沿 `agent.rs` 的 Turn、`session.rs` 账本和 `headless.rs` 恢复路径，区分临时执行权限与持久偏好。
  - `M4-4-P05`（T7/T8、S1/U2）核对 `update.rs` 模型重建与 `apply_compact_summary` 两条路径，补齐压缩中的裁决交接、迟到回执和清除失败重试。
  - `M4-4-P06`（T5、A3）复核 Git 取消路径，明确自动提交准入与提交后的限时取证。
  - `M4-4-P07`（T4、A2）按默认子工具集合核对越界写入通道，区分内置写工具和宿主账本。Linux 真执行通过产品 trampoline 验收。
  - `M4-4-P08`（T6、C1）按 `provider.rs` 和 CLI 契约区分匿名 compatible、默认缺 key 和未知工具退出码。
  - `M4-4-P09`（T7/T8、U2）补齐目标头写入回执与切换的顺序及裁决提示，按有盘、无盘和取消后立即退出路径复核。
- **未解决 P0/P1、待确认事项及新增延后 P2** 均无。**具备开工条件**，实施另行授权。
