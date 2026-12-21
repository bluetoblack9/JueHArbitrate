# M4 — 工作编排阶段拆分

> 基线为 M3 收口提交 `361cf2e`。进度见[迁移表](../MIGRATION.md)，三平台真实终端[手测 TODO](../deferred.md#m3-收口核对)独立跟踪。本文划分交付范围、依赖和验收重点，具体执行计划另写。
>
> 遵循[重写总纲](../seek-rust-rewrite-plan.md)与 [CLI 契约](../cli-source-audit.md)。上游路径以本地 Seek 的[锁定提交](../../UPSTREAM-REFERENCE.txt) `cb27b90d2979f5f840526100b28ade586d034df9` 为准。仅静态查阅源码、同包测试和设计文档。实现、构建、测试和验收均使用 Rust，不引入 Go 依赖，不读写或迁移旧配置与记录。

## 1. 阶段目标

让 `arbitrate` 能在隔离工作树中并行执行子任务，在同一会话中迭代至目标达成，并由系统调度器触发定时任务。接通 M2 预留的四个工具和 M3 的交互入口。M4 交付子代理项目列表与增量跟踪能力，Web 面板、SSE、ACP 接入及语音前端由 M5 负责。

锁定版本的设计入口为 `docs/prd/feature-orchestration.md`、`docs/prd/archive/feature-{subagent,goal,autopilot,routines}.md` 和 `docs/guide-cron.md`。下表各包均相对上游 `internal/`，还需结合 `cmd/seek/main.go` 的实际装配核对。设计稿中尚未落地的设想不自动纳入范围。

## 2. 六份执行计划

| 计划 | 前置 | 主要源码与交付范围 | 可独立验证的结果 |
| --- | --- | --- | --- |
| **1 工作树** | M3 基线 | `worktree`、`worktreecli`、`tools/{enterworktree,exitworktree}`。管理创建、列表、退出、救援及回收，接通 `arbitrate worktree list\|gc`、`/worktrees` 与两个工具。 | 临时 Git 仓库内并行创建互不干扰，重启可列出。脏树保留、主动丢弃前的救援及启动和手动 GC 均有验证。非 Git 环境按能力降级。 |
| **2 代理定义与前台运行** | 1 | `agentsmgr`、`agentscli`、`subagent/{types,templates,custom,routing,manager,index,transcript,wireformat}.go`、`tools/agent`。接入类型注册表、动态 schema、前台执行器与工作树隔离，记录启动和终态事件并生成基础索引视图。 | `arbitrate agents list\|check\|create\|remove` 管理定义。自定义类型、路由、权限、子会话、成本和摘要贯通。两个同步调用可在独立工作树并行。 |
| **3 后台、续作与交互** | 2 | `subagent/{index,manager,notifier,resume,follow}.go`、`subagent/background_test.go`、`tools/agent`、`tui/subagent_wake.go`。补齐前后台续作、增量视图、通知、恢复和关闭。 | `agent` 支持 `session_id` 和 `run_in_background`。验证取消归属、容量竞争、孤儿标记、通知去重及重启恢复。`/agents`、`/agents --all`（含 `-a`）、`/agents types` 和徽章可用。 |
| **4 目标循环与无人值守** | 3 | `goal`、`autopilot`、`tui/goal.go` 与会话恢复路径。接通 `arbitrate goal run`、`arbitrate autopilot run`、`/goal` 与目标徽章。 | 单会话循环按原因停止。多任务拆分、并行、取消、局部失败与报告可验证。工作树留待审阅，只在本地提交。通知通过接口交给计划 6 装配。 |
| **5 调度与执行** | M3 基线，可独立验证 | `routines` 的 schedule、job、store、flock、run、tick、env、trigger 和 GC，`tools/wakeup`。用进程与通知替身验证三种任务入口、子命令参数和事件分发。 | 固定时钟下验证持久化、跨进程互斥、并行执行、失败计次、触发文件和清理。覆盖一次性唤醒从登记到重启后触发的完整路径。 |
| **6 调度接线与阶段验收** | 4、5 | `routinescli`、`routines/{notify,webhook,feishu_bot}.go` 及平台实现、根 CLI 与 TUI。接通 `arbitrate cron`、启动 tick、`schedule_wakeup`、徽章、通知和三平台调度模板。 | 用真实入口和本地替身串联普通任务、goal、autopilot、唤醒与外部触发。汇总四工具、CLI、TUI、恢复与三平台验收证据。 |

## 3. 跨层契约与边界

### 3.1 分层与注册

- `arbitrate-tools` 负责工作树、调度、四个工具和 [AgentSpawner](../../crates/arbitrate-tools/src/spawner.rs) 请求与结果。`arbitrate-agent` 实现派生、目标循环和多任务编排。计划 2、3 扩展现有派生接口，覆盖路由、后台和续作。调度通过进程或回调触发执行，tools 禁止反向依赖 agent、TUI 或 surfaces。
- 根 CLI 装配能力并沿用预分发与位置入口的先后顺序。前者含 `agents`、`worktree`、`cron`，后者含 `goal` 和 `autopilot`。保留帮助、参数截断、输出流和退出码差异。TUI 从 [M4Slots](../../crates/arbitrate-tui/src/ports.rs) 接入，补足目标控制、后台唤醒和异步通知，避免在帧循环内等待磁盘、Git 或网络。
- 在对应计划中按实际能力开放 `enter_worktree`、`exit_worktree`、`agent`、`schedule_wakeup`，同步调整 [D15](../DECISIONS.md) 对应的[白名单](../../crates/arbitrate-tools/src/tools/session.rs)与测试。完整集合从 24 个增至 28 个静态逻辑工具，MCP 另计。工作树管理器、已保存的父会话和子代理管理器、调度 Store 分别决定工具是否可用。缺失工具仍按未知名处理，MCP 同名不得冒充内置工具。

### 3.2 工作树与子代理

- Git 使用直接参数调用。仅管理 Rust 自建的目录、分支和引用。区分干净退出、保留脏树及显式丢弃，拒绝误指项目根或外部工作树。计划 1 核对含未跟踪文件的救援完整性和并发救援的唯一性，救援失败时中止丢弃。区分救援引用清理（默认 48 小时）和孤儿回收（默认 7 天）。回收前核对归属、活动状态、未合并提交和 Git 的脏树或锁定拒绝。计划 1 重点验证创建时基线与当前分支尖端不一致的情况，避免误删未审阅成果。
- 类型沿用 `arbitrate-core` 注册表与作用域优先级。显式 provider/model 优先，定义补缺，再按路由规则推断或继承。首次请求前确定性生成并冻结 `agent` schema，跨启动与跨轮次验证字节稳定。只读调度允许并发，子代理实际权限仍受父策略和工具子集约束，深度上限为 1。
- 每个子任务有独立上下文、预算、记录和 Tracker。父级通过 `Tracker::adopt_child` 汇总成本，工具只回传规定的摘要与元数据。续作从同项目可续作的历史重建，生成新子 ID 并记录来源，不重复计费。同步隔离结束后清理干净工作树并保留脏树。清理独立于已取消的轮次，清理失败保留原结果并附诊断。后台派生和后台续作拒绝工作树隔离。
- 前台随当前轮取消，后台随会话关闭。新建与续作共用并发上限。重启时核对同项目并行会话的存活边界，对中断记录做孤儿标记，恢复当前父会话未投递的通知。TUI 唤醒只刷新显示，下一次提示前投递结果。项目列表与增量跟踪共用事件折叠规则。

### 3.3 目标循环与无人值守

- `goal` 在同一会话追加下一轮指令，独立裁判请求不改变会话前缀。默认最多 25 轮，连续 3 轮无工具调用判为停滞。裁判失败按未达标处理。分别核对无界面驱动的预算、超时、取消、工作失败与 TUI 的状态查询、清除、Esc、恢复和过期裁决丢弃。
- `autopilot` 限制拆分任务数和并发数，默认各为 8。每个任务使用独立工作树，缺少隔离能力时禁止回退到用户工作目录。单任务失败不阻断其余任务。成功时尝试本地提交，失败时保留现场。按任务顺序汇总状态、用量、估算成本、提交和差异统计，报告估算不改写 Tracker 锁定成本。
- 两个无人值守 CLI 入口均有 30 分钟总时限。按 `cmd/seek/main.go` 核对 goal 主执行器与 autopilot 子执行器的 shell 守卫，拒绝自动推送、修改远端、创建或合并 PR 等操作。该命令检查与平台沙箱分别验证。交互式 `/goal` 继续使用当前会话的权限策略。

### 3.4 调度、通知与无盘模式

- 由系统调度器每分钟执行 `arbitrate cron tick`，不引入常驻进程。覆盖 `arbitrate cron` 下的 `create`、`list`、`delete`、`run`、`tick`、`config check`、别名与 `--probe`。普通启动的自动 tick 受 `-no-cron-tick` 控制，ACP 单独跳过。直接执行 cron 子命令在预分发时返回。三平台模板参照本地 `docs/guide-cron.md`，使用新命令和数据目录。
- 时间表达式覆盖间隔、别名与五字段 cron。tick 以非阻塞全局锁防重入，到期任务可并发，手动与自动执行共用单任务锁。无到期任务时仍处理触发文件和历史清理。外部 JSON 触发独立验证静置期、有效期、异常隔离和消费，不登记为周期任务。
- `schedule_wakeup` 注册一次性任务，延迟 60–86400 秒，以独立进程执行自含提示。以 Store 的 `MarkRun` 更新为计次依据。即使子进程构造或运行日志创建失败，也会尝试计次。失败、超时和取消均可消耗唯一一次机会，计次成功即移除。锁冲突跳过不消耗次数。分别验证普通子进程的 `-p`、`--no-save` 和可选 `--yolo`，以及 `goal run`、`autopilot run` 的独立参数和工作目录。
- 沿用 [D10](../DECISIONS.md) 与[无盘写入边界](../m2-state-schema.md) §9.1。区分启动时自动写入、显式授权工具的副作用和独立调度任务。上游启动 tick 与唤醒工具注册均未直接以 `--no-save` 为开关。上游空闲 tick 也可能创建锁文件。Rust 按 D10 约束无盘启动，不自动进入会落盘的 tick 路径。显式 `arbitrate cron tick` 和获准的 `schedule_wakeup` 分开验证。计划 5、6 覆盖空目录与已有任务两种基线，记录相对上游的行为差异。
- 验证环境覆盖、执行记录、取消与超时、平台通知、Webhook 事件过滤与重试、飞书机器人及可注入的语音通知接口。区分定时任务、触发文件、交互完成、goal 与 autopilot 的事件来源和失败处理。测试仅使用本机回环与替身。

## 4. 验收与风险

| 关注点 | 上游静态核对起点 | Rust 验收重点 |
| --- | --- | --- |
| Git 与权限 | `worktree/worktree_test.go`、两项工作树工具测试、`subagent/manager_test.go` | 临时仓库、并行隔离、救援失败、过期与未合并分支保护、权限只收紧 |
| 类型与运行记录 | `agentscli`、`agentsmgr` 同包测试，`tools/agent/schema_dynamic_test.go`、`cmd/seek/subagent_{route,transcript}_test.go` | 自定义类型覆盖、动态 schema、跨提供方路由、历史隔离和成本归集 |
| 取消和恢复 | `subagent/{background,manager_continue,manager_continue_bg,resume,follow}_test.go`、`tui/subagent_wake.go` | 取消、关闭、重启、重放与终态竞争，通知不重复，旧数据诱饵保持不变 |
| 自动执行 | `goal/{goal,judge,agentworker}_test.go`、`autopilot/{autopilot,fleet,guard_lane,report}_test.go` | 模型替身验证达标和各停止原因，部分失败与远端写入拒绝，工作树可供审阅 |
| 调度与通知 | `routines/{schedule,store,tick,trigger,webhook,goal_job,autopilot_job}_test.go`、`tools/wakeup/wakeup_test.go`、`routinescli` 同包测试 | 固定时钟、跨进程竞争、重启、失败计次、回环通知与 CLI 输出流 |
| 集成 | [M2 移交项](../deferred.md)、[M3 占位接口](m3-tui.md#33-核心跨层-trait-与模块接口)、总纲约束 1–13 | 工具白名单与前缀稳定性、会话切换、无盘和信任边界、依赖图、三平台原生 CI 与 Linux musl |

各计划按实际触及的包补齐同包测试、调用方和配置路径。新增持久化结构使用 Rust 自有版本，验证创建、重启、损坏处理与旧目录隔离。阶段签收汇总行为覆盖记录，按事先登记的 Rust 性能预算测量空闲 tick 冷启动，单列三平台调度模板实测结果。M3 手测延期只适用于原清单。
