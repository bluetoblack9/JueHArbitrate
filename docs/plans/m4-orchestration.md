# M4 — 工作编排阶段拆分

> 基线为 M3 收口提交 `361cf2e`。进度见[迁移表](../MIGRATION.md)，三平台真实终端[手测 TODO](../deferred.md#m3-收口核对)独立跟踪。本文划分交付范围、依赖和验收重点，具体执行计划另写。
>
> 遵循[重写总纲](../seek-rust-rewrite-plan.md)与 [CLI 契约](../cli-source-audit.md)。上游路径以本地 Seek 的[锁定提交](../../UPSTREAM-REFERENCE.txt) `cb27b90d2979f5f840526100b28ade586d034df9` 为准。仅静态查阅源码、同包测试和设计文档。实现、构建、测试和验收均使用 Rust，不引入 Go 依赖，不读写或迁移旧配置与记录。

## 1. 阶段目标

让 `arbitrate` 能在隔离工作树中并行执行子任务，在同一会话中迭代至目标达成，并由系统调度器触发定时任务。接通 M2 预留的四个工具和 M3 的交互入口。M4 交付子代理项目列表与增量跟踪能力，Web 面板、SSE、ACP 接入及语音前端由 M5 负责。

锁定版本的设计入口为 `docs/prd/feature-orchestration.md`、`docs/prd/archive/feature-{subagent,goal,autopilot,routines,mobile-push}.md` 与 `docs/guide-{cron,webhooks}.md`（均位于锁定上游仓库）。下表各包均相对上游 `internal/`，还需结合 `cmd/seek/main.go` 的实际装配核对。设计稿中尚未落地的设想（如 `subagent` 独立子命令、未接线的 `Definition.{Effort,MaxTurns}` / `subagent_{start,stop}` 钩子与 `MapToProject` 的 shell 接线）不自动纳入范围。

## 2. 六份执行计划

| 计划 | 前置 | 主要源码与交付范围 | 可独立验证的结果 |
| --- | --- | --- | --- |
| **1 工作树** | M3 基线 | `worktree`、`worktreecli`、`tools/{enterworktree,exitworktree}`，补齐 `arbitrate-core::paths::project_worktrees`。管理创建、列表、退出、救援及回收，接通 `arbitrate worktree list\|gc`、`/worktrees` 与两个工具。 | 临时 Git 仓库内并行创建互不干扰，重启可列出。脏树保留、主动丢弃前的救援及启动和手动 GC 均有验证。非 Git 目录仍注册工具，调用时报告 Git 错误、`--no-save` 跳过启动 GC。 |
| **2 代理定义与前台运行** | 1 | `agentsmgr`（归 `arbitrate-state`）、`agentscli`、`subagent/{types,templates,custom,routing,manager,index,transcript,wireformat}.go`、`tools/agent`。接入类型注册表（复用 M0 `arbitrate-core::agenttypes`）、动态 schema、子代理隔离工具会话缝隙、前台执行器与工作树隔离，记录启动和终态事件并生成基础索引视图。 | `arbitrate agents list\|check\|create\|remove` 管理定义（损坏定义文件在 `agents check` 中必报非零退出）。自定义类型、路由、权限、子会话、成本和摘要贯通。两个同步调用可在独立工作树并行。 |
| **3 后台、续作与交互** | 2 | `subagent/{index,manager,notifier,resume,follow}.go`、`subagent/background_test.go`、`tools/agent`、`tui/subagent_wake.go`。补齐前后台续作、增量视图（`Follower` 解耦 `Manager` 供 M5 SSE 复用）、通知、并发存活边界恢复和关闭。 | `agent` 支持 `session_id` 和 `run_in_background`。验证取消归属、容量竞争、并行会话存活边界与孤儿标记、通知去重及重启恢复。`/agents`、`/agents --all`（含 `-a`）、`/agents types`（无盘亦可用）和活跃/待读徽章可用。 |
| **4 目标循环与无人值守** | 3（强运行依赖 1、2，串行减冲突） | `goal`、`autopilot`、`tui/goal.go`、`Session.goal` 持久化与恢复路径。接通 `arbitrate goal run`、`arbitrate autopilot run`、`/goal` 与目标徽章。 | 单会话循环按原因停止，恢复会话自动重挂目标。多任务拆分、并行、取消、局部失败与报告可验证。工作树留待审阅，只在本地提交。通知通过扩展后的接口交给计划 6 装配。 |
| **5 调度与执行** | M3 基线，可独立验证 | `routines` 的 schedule、job、store、flock（复用 `std::fs::File::try_lock`）、run、tick、env、trigger、speaker 回调槽和 GC，`tools/wakeup`。用进程与通知替身验证三种任务入口、子命令参数和事件分发。 | 固定时钟下验证 UTC 表达式、持久化、跨进程互斥、并行执行、失败计次、外部触发文件和清理。覆盖一次性唤醒从登记到重启后触发的完整路径。 |
| **6 调度接线与阶段验收** | 4、5 | `routinescli`、`routines/{notify,webhook,feishu_bot}.go` 及平台实现、根 CLI 与 TUI。接通 `arbitrate cron`、启动 tick、`schedule_wakeup`、徽章、通知（含 `session_notify_seconds` 门控）和三平台调度模板。 | 用真实入口和本地替身串联普通任务、goal、autopilot、唤醒与外部触发。汇总四工具、CLI、TUI、恢复与三平台验收证据。 |

## 3. 跨层契约与边界

### 3.1 分层、注册与接口演进

- `arbitrate-state` 承接 `agentsmgr`（与 `skillmgr` 同层）及需要跨 crate 复用的纯持久化结构（`subagents.jsonl` 索引、子会话转录与解耦 `Manager` 的增量跟踪器 `Follower` 均落位 `arbitrate-state::subagents`，保持 `state` 零网络/零 Tokio，供 M5 SSE 直接复用）。`arbitrate-tools` 负责工作树、调度、四个工具、子代理隔离 `ToolSession` 构造缝隙和 [AgentSpawner](../../crates/arbitrate-tools/src/spawner.rs) 请求与结果。`arbitrate-agent` 实现派生、目标循环和多任务编排。计划 2、3 扩展现有派生接口，覆盖路由、后台和续作。调度通过进程或回调触发执行，`arbitrate-tools` 禁止反向依赖 `agent`、`tui` 或 `surfaces`（遵循 [D02](../DECISIONS.md)）。
- 根 CLI 依次处理 `agents`、`worktree`、`cron` 等预分发入口与 `goal`、`autopilot` 两个位置入口。位置入口支持前置全局 flag，动词后的位置参数用作子命令和条件或目标。两入口在 TTY 与非 TTY 下共用无交互路径，跳过向导、PATH 提示、信任询问、stdin 读取和 TUI。保留帮助、输出流及退出码差异。[位置参数契约](../../tests/fixtures/cli-subcommands.json)
- TUI 经 `M4Slots` 接入。`/worktrees` 与 `/agents`（含 `--all`/`types`）通过异步宿主命令执行，`Status.{agents,bg_done,cron}` 经非阻塞快照或唤醒刷新。`GoalPanelProvider` 提供活动状态同步、异步目标写入与可取消的裁决请求，TUI 按当前会话、目标与工作轮核对回执。磁盘、Git 和网络操作均在帧循环外执行。Plan 6 扩展 `SessionNotifier` 的事件类型、耗时门控（`session_notify_seconds` 默认 60 秒，`0` 禁用）和 Esc 取消抑制。[M4Slots](../../crates/arbitrate-tui/src/ports.rs)、[M3 §3.3](m3-tui.md#33-核心跨层-trait-与模块接口)
- 在对应计划中按实际能力开放 `enter_worktree`、`exit_worktree`、`agent`、`schedule_wakeup`，同步调整 [D15](../DECISIONS.md) 对应的[白名单](../../crates/arbitrate-tools/src/tools/session.rs)与测试，并**保留** [mcptool/bridge.rs](../../crates/arbitrate-tools/src/mcptool/bridge.rs) 的保留名防冒充守卫（可选内置工具不可用时，MCP `NoPrefix` 仍不得冒充同名内置工具）。完整集合从 24 个增至 28 个静态逻辑工具，MCP 另计；缺失工具仍按未知名处理。新工具须显式覆写 `Tool::plan_analyze_check`（默认 fail-closed 拒绝）：`enter_worktree`/`exit_worktree` 与 `schedule_wakeup` 在 `PlanAnalyze` 拒绝，`agent` 在 `PlanAnalyze` 放行只读/计划类子代理并由子策略收紧。

### 3.2 工作树与子代理

- Git 使用直接参数调用，无 shell 拼接。Rust 仅管理自有目录（`Paths::project_worktrees`）下可证明归属的工作树，使用 `refs/arbitrate/worktrees/<id>`、`refs/arbitrate/discarded/<ts>-<unique>`。自动分支为 `arbitrate/wt/<id>`，也允许指定非保留的新分支，退出和回收均保留自定义分支，绝不触碰历史 `refs/seek/*` 或 `seek/wt/*`。区分干净退出、保留脏树及显式丢弃，拒绝误指项目根或外部工作树。计划 1 核对含未跟踪文件的救援完整性和并发救援唯一性，救援失败时中止丢弃。区分救援引用清理（默认 48 小时）和孤儿回收（默认 7 天）；回收前核对归属、活动状态、未合并提交（含创建基线与当前分支尖端不一致场景）及 Git 脏树/锁定拒绝。`--no-save` 启动跳过自动 `PruneDiscarded`/`PruneOrphans`（[D10](../DECISIONS.md)），并明确 `enter_worktree`/`exit_worktree` 在无盘下的可用性边界。
- 类型沿用 `arbitrate-core::agenttypes` 注册表与作用域优先级。显式 provider/model 优先，定义补缺，再按路由规则推断或继承（计划 2 明确跨提供方路由时 `think`/`fim_complete`/`web_search` 的 DeepSeek 工具裁剪口径）。`AgentTool` 实例首次请求前确定性生成并冻结自身 `schema_json`（不使用进程级可变全局缓存），跨启动与跨轮次验证字节稳定。只读调度允许并发，子代理实际权限经 `Policy::spawn` 单调收紧且受工具子集约束，深度上限为 1。
- Plan 2 生产接线由持久化父会话提供 `agent`，动态 schema 按实例冻结。子工具先与父最终注册表求交，非 DeepSeek 直连子移除 `think` 和 `fim_complete`。`web_search` 使用父已开放的独立搜索能力，保留子级重复检查与计费。具名 GLM/OpenCode 优先各自环境和配置地址，显式 `--base-url` 为两者共同的后备端点。索引与转录见 [Schema §11](../m2-state-schema.md#11-代理定义与子会话m4-plan-23)。
- 每个子任务拥有独立上下文、预算、记录、Tracker、全新 `fsobserve::Store`、独立 `RepeatGuard` 与禁用的 `CheckpointSlot`（不把工作树编辑记入父检查点），并通过 `Tracker::adopt_child` 向父级汇总成本，工具只回传规定摘要与元数据。续作从同项目可续作历史重建，生成新子 ID 并记录来源，不重复计费。普通 `agent` 同步隔离结束后清理干净工作树并保留脏树；清理独立于已取消轮次，失败保留原结果并附诊断。后台派生和后台续作拒绝工作树隔离，**先校验再建工作树**（修复上游先建后拒导致的工作树泄漏）。
- `autopilot` 通过专用管理器复用前台执行和终态记录。每项持有自己的托管工作树，子执行器停止后才允许提交与取证。成功、失败、取消或无变化的现场均保留登记。确认停止后释放占用，无法确认时保留占用到会话结束并记录诊断。[生产 Fleet](../../crates/arbitrate-agent/src/autopilot/fleet.rs)
- 前台随当前轮取消，后台随会话关闭；新建与续作共用并发上限。`SessionRuntime` 在注册父钩子前捕获调用方 `base_hooks` 并按 `MemoryHook` → `bgNotifier` → `ShellRunner` → `skill-distill` 顺序装配，子代理通过 `clone_for_subagent` 排除所有父会话通知器（含宿主预注册的 `Notifier`） 并独立挂载子级钩子（既不吸父通知也不重复挂载），动态读取当前 `active_id`/`skills_slot`。`bgNotifier` 经 `PrePromptOut::on_commit` 无损投递（取消或后续钩子失败不丢失）并异步持久化 `Event::notified`，由 `watch` 驱动的 `flush_notified` 保证读盘/切会话/关闭零重复。`/clear` 在 `store.create` 成功后复核取消，取消时在独占锁内清理新建会话头并保留原会话。越过不可逆点后经 `draining` 排空后台、递增代次，直至旧会话结束钩子完成并发布新父 ID 和计费状态才恢复准入，仅在 `!closed && session_cancel.is_some()` 时轮转 `session_cancel`（不写磁盘 `notified` 保留旧会话 `-resume` 回填）；`/compact` 与 `/branch` 使用 `Tracker::cumulative_with_cost()` 原子配对读写，并在清理旧检查点后经 `SessionWriter::into_lock()` 暂持旧父 D08 锁直至该父会话全部后台终态写盘完毕。退出时早于 `tools.shutdown()` 取消并排空后台子代理。重启时利用 D08 会话锁核对同项目并行会话存活边界（相对上游全量标孤儿的有意加固），对中断记录做孤儿标记并恢复当前父会话未投递通知。TUI 唤醒刷新显示与徽章，下一次提示前投递结果。`subagents.jsonl` 与子会话记录使用 `schema_version = 1` + `i64` Unix 秒（UTC），在同一 PR 同步回写 [m2-state-schema.md](../m2-state-schema.md)。

### 3.3 目标循环与无人值守

- `goal` 在同一会话追加下一轮指令，独立裁判请求与工作历史、账本和 token 预算隔离。默认最多 25 轮，连续 3 轮无工具调用判为停滞，裁判失败按未达标处理。有盘 `goal run` 提交每个内部工作轮，也支持遵循 D10 的无盘运行。交互式 `/goal` 将条件写入会话头，并在裁判可用时通过 `Startup.resume_goal` 恢复。交互目标可查询、清除或用 Esc 停止，活动期间抑制下一轮预测，并按当前会话、目标及工作轮丢弃过期裁决。交互式 `/goal` 使用当前会话权限策略。[Schema §2.2](../m2-state-schema.md#22-line-1-header-json-精确字段表)
- 两个无人值守 CLI 驱动的总时限均为 30 分钟。提供方构造后先检查条件或目标，再检查当前车道的 DeepSeek 客户端，随后为 `autopilot` 校验有盘模式与 Git 工作目录。`autopilot` 在拆分前还要确认父会话、子代理管理器和工作树管理器可用。裁判、拆分和 Fleet 报告估价采用装配时的有效模型，优先使用非空显式值、恢复值、提供方默认值。两入口运行偏好为 `Yolo`，用户原有偏好用于持久化，工作流与项目信任继续按 D11/D12 判定。[无人值守入口](../../src/cli/unattended.rs)
- `autopilot` 的拆分和并发上限默认各为 8，专用管理器的并发容量至少达到本次并发上限。各任务独立建树与执行，建树失败计为单项失败。取消停止新任务准入并等待在途前台任务收尾。成功任务在对应分支尝试本地提交，开始前复核取消，开始后限时确认已落地的提交。按任务顺序汇总状态、用量、估算成本、提交和差异统计，Tracker 继续使用逐轮锁定成本。[多任务驱动](../../crates/arbitrate-agent/src/autopilot/mod.rs)、[生产 Fleet](../../crates/arbitrate-agent/src/autopilot/fleet.rs)
- `goal` 主 Bash 与 `autopilot` 子 Bash 通过 `BashOptions.command_guard` 共用守卫，拒绝匹配的 `git push`、`git remote` 修改、`gh pr/repo/release` 写操作和 `gh api`，供 M5 ACP 复用。`autopilot` 子任务在父权限和工具交集内收紧，`write` 与 `edit` 仅可落在自己的实际工作树内。子工具集剔除额外工作树操作与共享技能、记忆写工具，禁用共享记忆的自动写回。宿主保留计费、审计、转录和索引，受信任 hooks 与 MCP 按 D12 执行。操作系统沙箱覆盖 `autopilot` 子 Bash，平台能力见 D13。[共享 Bash 守卫](../../crates/arbitrate-agent/src/autopilot/guard.rs)、[D11–D13](../DECISIONS.md)

### 3.4 调度、通知与无盘模式

- 由系统调度器每分钟执行 `arbitrate cron tick`，不引入常驻进程。覆盖 `arbitrate cron` 下的 `create`、`list`、`delete`、`run`、`tick`、`config check`、别名与 `--probe`（核对 [CLI 契约](../cli-source-audit.md) 中 `--timeout` 仅属 `cron run`、`create --autopilot/--goal` 及 `list --json` 空集口径）。普通启动自动 tick 受 `-no-cron-tick` 控制，跳过 `acp`、`autopilot` 与 `--no-save`（[D10](../DECISIONS.md)）；`cron run` 派生 `goal run`/`autopilot run` 子进程时须阻断自动 tick 递归（如透传 `-no-cron-tick`），并明确短生命周期 `-p`/`-json` 退出时的后台 tick 取消收尾。直接执行 `cron` 子命令在预分发时返回。三平台模板参照锁定上游 `docs/guide-cron.md` 适配为 `arbitrate` 命令与 `~/.arbitrate` 路径并落盘至仓库活动文档。
- 时间表达式覆盖 `@every`（下限 1 分钟）、别名与五字段 cron：**一律按 UTC 与纯 `std` 日历运算求值**（零 `chrono`/`time`，遵循 [D05](../DECISIONS.md)），并沿用上游 `schedule.go` 语义（月日与星期取逻辑与 `&&`、星期仅 `0–6`）。tick 以非阻塞全局锁（`File::try_lock`）防重入，到期任务可并发，手动与自动执行共用单任务锁。无到期任务时仍处理触发文件和历史清理。外部 JSON 触发遵循 `trigger.go` 实际字段（`project_root`/`ttl_minutes`/`created_at`，勿误用上游文档中的旧字段名），独立验证静置期、有效期、异常隔离和消费，不登记为周期任务。
- 持久化契约遵循 [D01](../DECISIONS.md)/[D05](../DECISIONS.md)/[D09](../DECISIONS.md)：`jobs.jsonl` 与 `runs/<id>.jsonl` 使用 Rust 自有 `schema_version = 1` + `i64` Unix 秒（UTC）并回写 [m2-state-schema.md](../m2-state-schema.md)，`jobs.jsonl` 遇损坏或未知版本明确报错而非静默跳过以免重写丢任务；`triggers/<id>.json` 与 `cron/env` 按公开外部文件契约解析，不强加 `schema_version`。
- `schedule_wakeup` 注册一次性任务，延迟 60–86400 秒，以独立进程执行自含提示。以 Store 的 `MarkRun` 更新为计次依据；即使子进程构造或运行日志创建失败也会尝试计次。失败、超时和取消均可消耗唯一一次机会，计次成功即移除；锁冲突跳过不消耗次数。分别验证普通子进程的 `-p`、`--no-save` 和可选 `--yolo`，以及 `goal run`、`autopilot run` 的独立参数和工作目录。依据 [D10](../DECISIONS.md)/[D11](../DECISIONS.md)，计划 5 显式固化 `schedule_wakeup` 的 `--no-save` 注册边界、非只读/分析态策略（相对上游 `ReadOnly=true` 且无策略门控的有意收紧或差异说明），覆盖空目录与已有任务两种基线。
- Plan 4 由 `arbitrate-agent::Notification` 提供 `event`、`title` 和 `body`，两个 CLI 入口形成报告后向可选异步回调派发一次，交付失败保持原报告和退出码。`goal` 按达成与停止发 `goal.completed` 或 `goal.stopped`。`autopilot` 仅在非空任务全部失败时发 `autopilot.failed`，其余报告发 `autopilot.completed`。Plan 6 接入 Webhook、飞书与交互通知，Plan 5 承接调度存储和唤醒。[通知值](../../crates/arbitrate-agent/src/lib.rs)、[CLI 回调](../../src/cli/unattended.rs)
- 验证环境覆盖、执行记录、取消与超时、平台通知（Windows OS 桌面通知按上游与 D05 保持有意 no-op）、Webhook 事件过滤/重试（Webhook 按上游有意放行局域网/回环 `http://` 与 `https://`，区别于 `webfetch` [D14](../DECISIONS.md)）、飞书机器人及可注入的 `SpeakerDispatcher` 语音回调槽（真实 TTS 归 M5）。区分定时任务、触发文件、交互完成（`session_notify_seconds` 与 Esc 抑制）、goal 与 autopilot 的事件来源和失败处理；测试仅使用本机回环与替身。

### 3.5 Plan 6 实装接口

- 有盘会话由 `DynamicSessionSlots.wakeup` 接收可用的调度 Store，装配只读检查，首次写入时才创建目录。子会话的 `schedule_wakeup` 仍受父级已开放、子级有盘和工具交集约束。`--no-save` 跳过注册及自动 tick。工具保留名及分析态门控见 [D15](../DECISIONS.md) 和 [Schema §12](../m2-state-schema.md#12-定时调度与运行记录m4-plan-5)。
- `CronBadgeProvider` 异步刷新只读调度快照，渲染只读内存计数。`SessionNotifier` 接收会话 ID、已有的 `Notification { event, title, body }` 及 `CancelSignal`。空闲回执按当前流核对后发出 `session.completed`，耗时达阈值且未被 Esc 取消才生成通知。关闭时取消网络任务。参见 [M3 §3.3](m3-tui.md#33-核心跨层-trait-与模块接口)。
- 推送服务从用户配置建立共享客户端与飞书 token 缓存。桌面、可等待的 Webhook 及 Speaker 槽依次独立交付。调度父进程的 `cron.*` 与子进程的 goal/autopilot 报告是独立事件，用户按事件筛选。`--no-cron-tick` 仅控制自动扫描。CLI 已注入的报告回调优先于生产推送配置。[推送服务](../../crates/arbitrate-tools/src/routines/webhook.rs) · [Webhook 指南](../guide-webhooks.md)
- 手动运行的 CLI 回执取本次结合执行与结算的结果，仅本次结算返回删除才显示自删。自动与手动在单任务锁内核实执行资格，结算在 Store 写锁内核对本次任务身份，避免旧扫描或同名改写让新任务被误执行、误计次。详见 [Plan 6 的 T3](../superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md)。

## 4. 验收与风险

| 关注点 | 上游静态核对起点 | Rust 验收重点 |
| --- | --- | --- |
| Git 与权限 | `worktree/worktree_test.go`、两项工作树工具测试、`subagent/manager_test.go` | 临时仓库、并行隔离、`refs/arbitrate/*` 命名隔离、救援失败、过期与未合并分支保护、权限只收紧与 `PlanAnalyze` 门控 |
| 类型与运行记录 | `agentscli`、`agentsmgr` 同包测试，`tools/agent/schema_dynamic_test.go`、`cmd/seek/subagent_{route,transcript}_test.go` | 自定义类型覆盖与 `agents check` 损坏报错、无全局可变状态的冻结 schema、跨提供方路由、独立 `fsobserve`/禁检查点与成本归集 |
| 取消和恢复 | `subagent/{background,manager_continue,manager_continue_bg,resume,follow}_test.go`、`tui/subagent_wake.go` | 取消、关闭、重启、并行会话存活边界与孤儿标记、重放与终态竞争，通知不重复，旧数据诱饵保持不变 |
| 自动执行 | `goal/{goal,judge,agentworker}_test.go`、`autopilot/{autopilot,decompose,fleet,guard,guard_lane,report}_test.go`、`tui/goal_test.go` | 模型替身验证达标/停止原因与 `Session.goal` 恢复、并发 8 与 `PrefYolo` 装配修复、守卫列举的远端命令拒绝与 D13 Linux 写隔离、工作树可供审阅 |
| 调度与通知 | `routines/{schedule,store,tick,trigger,env,gc,flock,run,notify,webhook,feishu_bot,speaker,goal_job,autopilot_job}_test.go`、`tools/wakeup/wakeup_test.go`、`routinescli` 同包测试、`tui/session_notify_test.go` | 固定时钟 UTC 纯 `std` 求值、跨进程锁、重启、损坏保护、失败计次、回环 Webhook/飞书通知、`session_notify_seconds` 门控与 CLI 输出流 |
| 集成 | [M2 移交项](../deferred.md)、[M3 占位接口](m3-tui.md#33-核心跨层-trait-与模块接口)、总纲约束 1–14 | 四保留名与 MCP 防冒充、前缀稳定性、位置车道与 TTY 隔离、无盘和信任边界、依赖图、三平台原生 CI 与 Linux musl |

各计划按实际触及的包补齐同包测试、调用方和配置路径。新增持久化结构使用 Rust 自有版本并同步回写 [m2-state-schema.md](../m2-state-schema.md)，验证创建、重启、损坏处理与旧目录隔离；跨层 trait 变更在同一 PR 回写 [M3 §3.3](m3-tui.md#33-核心跨层-trait-与模块接口)。阶段签收汇总行为覆盖记录：计划 6 在实测前先登记 Rust 空闲 tick 冷启动性能预算，CI 覆盖三平台调度模板语法/内容生成测试，真实 OS 调度器（launchd/systemd/Task Scheduler）实测单列手工验证结果。M3 手测延期只适用于原清单。

## Review Status

- **状态**：已通过（已冻结，仅限 M4 阶段概要拆分；后续 6 份具体执行计划仍须独立评审）
- **计划基线（历史冻结记录）**：评审时正文第 1–65 行（含第 65 行末 LF，排除本节及前置空行），SHA-256 为 `e014652bdc0bd46303090207a8749082c2674b47fd6901be3d2903e423162af3`
- **本次阶段**：增量评审（阶段拆分概要粒度，继承前两轮完整评审）
- **常规预算**：完整评审 2/3，首次增量评审 1/2
- **后续阶段及本次实际轮次**：首次增量 1 轮，复核 §2–4 与 Plan 1 入口
- **评审基线**：[重写总纲](../seek-rust-rewrite-plan.md)（Global Constraints 1–14）、[DECISIONS.md](../DECISIONS.md)（`D01`–`D21`）、[CLI 契约](../cli-source-audit.md)、[m2-state-schema.md](../m2-state-schema.md)、[M3 阶段文档](m3-tui.md)、[dependency_graph.rs](../../tests/dependency_graph.rs)；Rust `main @ c87638b`（M3 收口 `361cf2e`）；本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（`internal/{worktree,worktreecli,agentsmgr,agentscli,subagent,goal,autopilot,routines,routinescli}`、`internal/tools/{enterworktree,exitworktree,agent,wakeup}`、`internal/tui/{subagent_wake,goal,commands,update_agent,view}.go`、`cmd/seek/main.go`、同包 `*_test.go` 及 `docs/prd/`、`docs/guide-{cron,webhooks}.md`）
- **功能覆盖**：上游 M4 全部 12 组包/工具及 CLI/TUI 入口已分配至 Plan 1–6（§2）与 6 组验收焦点（§4）；M5（Web/SSE/ACP/语音前端）与 M6 延后边界及设计稿未落地项（`subagent` CLI、`Definition.{Effort,MaxTurns}`、`subagent_{start,stop}` 钩子、`MapToProject` shell 接线）均已在 §1 明确排除。相对链接与上游路径已静态核对。
- **完整评审覆盖及复核**：已完成（第一轮分工作树/子代理、目标/无人值守、调度/唤醒三路并行核查并集中修正，第二轮独立复核通过）
- **已解决 P0/P1**：
  - `M4-P0-01`（§3.3）：`autopilot` OS 沙箱 `allow_network=false` 与 `D13` Linux Landlock fail-closed 冲突——明确 OS 沙箱仅作用于 `autopilot` 子代理 bash，Linux 显式传 `allow_network: true` 执行写隔离，`IsRemoteMutating` 仅拦截匹配命令。
  - `M4-P0-02`（§3.3）：上游 `autopilot` 两处装配缺陷（子代理并发默认 3 截断 8 任务、策略未提权至 `PrefYolo`）——明确登记为 Rust 有意修复。
  - `M4-P0-03`（§2、§3.1、§3.2、§3.4）：补齐 `agentsmgr` 归 `arbitrate-state`、`Paths::project_worktrees`、Git `refs/arbitrate/*` 与 `arbitrate/wt/*` 命名隔离，以及 `subagents.jsonl`/`jobs.jsonl`/`runs/*.jsonl` 自有 `schema_version = 1` + `i64` UTC 损坏报错规则 vs `triggers/*.json`（按 `trigger.go` 实际字段）/ `cron/env` 外部文件契约。
  - `M4-P0-04`（§3.1、§3.2）：补齐新工具 `Tool::plan_analyze_check` 覆写边界、子代理隔离 `ToolSession` 构造缝隙（独立 `fsobserve`/`RepeatGuard`/禁 `CheckpointSlot`）及保留 `mcptool/bridge.rs` 保留名防冒充守卫。
  - `M4-P0-05`（§2、§3.2、§3.4）：补齐 `--no-save`（`D10`）跳过工作树启动 GC、`autopilot` 拒绝无盘、`schedule_wakeup` 与 `enter_worktree`/`exit_worktree` 无盘及分析态边界，以及启动 tick 跳过 `autopilot`/阻断 `cron run` 子进程递归与短命令退出收尾。
  - `M4-P1-01`（§3.1、§3.3、§3.4）：明确 M3 `M4Slots` 需演进并同 PR 回写 `M3 §3.3`，`/worktrees`/`/agents` 异步执行与状态栏非阻塞刷新、`GoalPanelProvider` 交互与 `Session.goal` 持久化恢复、`SessionNotifier` 扩展事件类型与 `session_notify_seconds`/Esc 抑制。
  - `M4-P1-02`（§3.1、§3.3）：明确保留 `args.rs` 位置参数并按 `cli-subcommands.json` 支持前置全局 flag、`goal`/`autopilot` 排除 TTY 交互向导/TUI，以及非 DeepSeek 降级校验顺序与 `goal run` 落盘边界。
  - `M4-P1-03`（§3.2）：明确 `bgNotifier` 早于 `ShellRunner` 注册、子代理 `clone_without` 排除、`active_id`/`skills_slot` 实时绑定、退出排空、`/clear` 隔离旧通知、D08 锁并发存活边界加固、`agent` 先验后台+隔离冲突防泄漏、每实例冻结 schema 无全局可变状态。
  - `M4-P1-04`（§1、§3.4、§4）：固定五字段 cron 按 UTC 纯 `std` 求值（遵循 `D05`）与 `DOM && DOW` / `DOW 0–6` 语义；明确 Webhook 放行局域网/回环（区别于 `D14`）、Windows 通知 no-op、`docs/guide-cron.md` 上游归属与模板 CI/手工实测分工；补齐 `总纲约束 1–14` 及缺失测试锚点。
  - `M4-P1-05`（§2、§3.2）按 `cmd/seek/main.go` 与 `TestCreate_CustomBranchAndBase` 核对非 Git 注册、自动分支与自定义新分支，归属及删除边界已区分。
  - `M4-P1-06`（§3.3、§4）按 `internal/autopilot/guard.go`、D13 与子策略收紧约束核对父策略初始化和命令匹配范围，去除 Linux 网络隔离误读。
- **未解决 P0/P1**：无
- **延后 P2**：`docs/MIGRATION.md` §3.3 Plan 2 目标落点行当前未列 `arbitrate-state`（`agentsmgr` 落点），不属于本次目标文件范围，留待后续更新 `MIGRATION.md` 时顺带对齐。
- **最终开工结论**：**具备开工条件**（可据此进入 Plan 1 工作树的详细执行计划编写与独立评审）。
