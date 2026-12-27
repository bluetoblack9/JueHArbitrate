# M4 Plan 3 后台、续作与交互代码评审

- **状态**：本地代码评审通过。最新基线、复评和验证结果见文末独立全量复评。

## 首次完整评审
- **目标计划及冻结基线**：[执行计划](../superpowers/plans/2026-12-24-m4-plan3-background-resume-tui.md)正文第 1–157 行，SHA-256 为 `df8630205e75c17a5da986722fdada1cb56a88ea0fd26cc498c5b7274074eb73`（复算时将已勾选项还原为未勾选、§3 最后一列还原为“待实施”；本次代码评审未修改冻结计划正文及 `## Review Status`）。[阶段规划](../plans/m4-orchestration.md)与相关权威文档基线已核对。
- **实施前基线及当前代码基线**：实施前基线为 `357735377fdc5bc4bb68608535a781810f3ae8a0`（`main`）；当前代码基线为分支 `feat/m4-plan3-background-resume-tui` 上基于 `357735377fdc5bc4bb68608535a781810f3ae8a0` 的全部 34 个变更/新增源码、测试与权威契约文档（含 `crates/arbitrate-core`、`crates/arbitrate-state`、`crates/arbitrate-tools`、`crates/arbitrate-agent`、`crates/arbitrate-tui`、`src/cli`、`tests/`、`docs/m2-state-schema.md`、`docs/plans/m3-tui.md`、`docs/plans/m4-orchestration.md`、`docs/MIGRATION.md`），内容校验摘要为 `528623cfd6f236dd29defe6db6a8075aa1eea5f24776f18622424692d2a04c0a`（按下方命令复算，不含执行计划与本评审记录自身）。
- **本次阶段**：完整评审
- **常规预算**：完整评审 2/3，首次增量评审 0/2
- **后续阶段及本次实际轮次**：无（第 1 轮三路独立静态审计覆盖 Core/State/Tools、Agent 并发与生命周期、TUI/CLI/Docs/边界，发现并修复 1 项 P0 `M4-3-C01`、4 项 P1 `M4-3-C02`–`M4-3-C05` 及 6 项 P2 加固项；第 2 轮独立复核确认全部 P0/P1 与加固项闭环且 0 新增 P0/P1，并完成全工作区 9 个 crate 与全部门禁验证）
- **完整评审覆盖及复核**：已完成
- **任务与验收覆盖**：见[计划 §3](../superpowers/plans/2026-12-24-m4-plan3-background-resume-tui.md#3-行为覆盖记录)全部 8 组行为覆盖映射，完整覆盖 T1–T8。本地 Seek 锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`，静态核对 `internal/subagent/{types,index,manager,notifier,resume,follow,wireformat,transcript}.go`、`internal/tools/agent/*`、`internal/tui/{subagent_wake,commands,statusbar,model,update,view}.go`、`cmd/seek/main.go`、同包 `*_test.go` 及 `docs/prd/`。相对上游的有意修复（`bg + worktree` 先验拒收防泄漏、`ContinueBackground` 补写 `background: true`、D08 会话锁并行存活边界、`Follower` 单句柄静默预填、`/clear` 不可逆点排空与代次隔离、`PrePromptOut::on_commit` 无损投递）均已按 M4 §3.2 实现并同步回写权威文档。`goal`/`autopilot` 归 Plan 4，`routines`/`schedule_wakeup` 归 Plan 5–6，Web/SSE/ACP 归 M5，M3 三平台真实终端手测继续按 [deferred.md](../deferred.md#m3-收口核对) 跟踪。
- **重写边界**：仅使用 Rust 与既有依赖，零新增第三方 crate，未引入或执行任何 Go 源码、模块、工具链或上游测试依赖；`Cargo.toml`、`Cargo.lock`、构建脚本、CI 配置、冻结资产（`assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`）与 `tests/fixtures/*` 零修改；命令与提示统一为 `arbitrate`，严格隔离 `~/.seek`/`.seek`（仅测试诱饵）。

```sh
{ git diff --name-only 3577353 -- crates src tests docs/plans docs/DECISIONS.md docs/m2-state-schema.md docs/MIGRATION.md; git ls-files --others --exclude-standard -- crates src tests; } | LC_ALL=C sort -u | xargs shasum -a 256 | shasum -a 256
```

## 已解决 P0/P1

| 编号 | 级别 | 问题、依据与修复位置 | 验证结果 |
| --- | --- | --- | --- |
| M4-3-C01 | P0 | `crates/arbitrate-agent/src/subagent/mod.rs`（`BgFlightGuard::drop`、`NotifiedFlightGuard::drop`、`register_bg_flight`、`commit_notified`）：原先在释放 `lifecycle` 互斥锁之后调用 `watch::Sender::send_replace(...)`，并发增减计数时后退出线程可能用旧值覆盖 `0`，导致 `await_bg_drain()` 或 `flush_notified()` 永久死锁。已将 4 处 `bg_tx`/`notified_tx` 的 `send_replace` 全部移入 `lifecycle` 锁临界区内执行（释放 `retained_locks` 仍保持在锁外），确保 `watch` 通道观测值与真实计数严格单调一致（依据计划 T3/T5 与 `session_tasks.rs` 同构约束）。 | `arbitrate-agent` `subagent::tests` 19/19 通过（新增压力回归 `concurrent_bg_drain_and_immediate_respawn_never_deadlocks_or_leaks_permit`），第 2 轮独立复核确认闭环 |
| M4-3-C02 | P1 | `crates/arbitrate-agent/src/subagent/mod.rs`（`spawn_background_detached`）：独立后台任务结束时原先先 `drop(bg_guard)` 再 `drop(permit)`（且未在任务顶部按逆序重绑定局部所有权），使得 `await_bg_drain()` 或 `reset_for_new_session()` 返回的瞬间共享并发信号量槽位仍可能短暂未释放，导致紧随其后的并发派生偶发误报 `too_many_subagents`。已在后台任务入口显式 `let bg_guard = bg_guard; let permit = permit;` 并调整全部 4 处显式退出点为先 `drop(permit)` 再 `drop(bg_guard)`，保证 `in_flight_bg == 0` 对外可见前信号量必已释放（依据计划 T3/T5）。 | `arbitrate-agent` `subagent::tests` 19/19 通过（由 `concurrent_bg_drain_and_immediate_respawn_never_deadlocks_or_leaks_permit` 覆盖），第 2 轮独立复核确认闭环 |
| M4-3-C03 | P1 | `crates/arbitrate-agent/src/subagent/mod.rs`（`spawn_background_detached`）：`started` 落盘后二次准入复核原先只检查 `!closed && !draining && generation == gen` 而未检查 `session_cancel` 是否已取消；同时 `active.insert` 之后、进入 `tokio::select!` 之前存在微小窗口且 `select!` 未加 `biased;`。已在复核点增加 `.filter(|sig| !sig.is_cancelled())`，在 `active.insert` 后若 `session_sig.is_cancelled()` 立即 `source.cancel()`，并为 `tokio::select!` 增加 `biased;`，消除取消边界下错误收养 `Tracker` 或漏取消竞态（依据计划 T3）。 | `arbitrate-agent` `subagent::tests` 19/19 与 `tests/subagent.rs` 24/24 通过，第 2 轮独立复核确认闭环 |
| M4-3-C04 | P1 | `src/cli/tui_host.rs`（`Subagents::query_panel`）：原实现未监听传入的 `cancel: CancelSignal`，在 `manager.list_project(...)` 内部等待 `flush_notified().await` 落盘期间被 TUI 取消查询或 `expire_queries()` 触发时无法及时退出。已使用 `tokio::select! { biased; () = cancel.cancelled() => return Err("cancelled".into()), result = manager.list_project(...) => result?, }` 接入取消信号（依据计划 T6 `SubagentPanelProvider::query_panel` 取消契约）。 | `arbitrate --lib` `cli::tui_host::tests::subagents_query_panel_cancels_while_notified_flush_blocks_on_index_lock` 1/1 通过，第 2 轮独立复核确认闭环 |
| M4-3-C05 | P1 | `crates/arbitrate-tools/tests/agent_tool.rs`、`crates/arbitrate-tools/tests/contracts.rs`：补齐 T2 §3 要求的两项验收用例缺口——`PlanAnalyze` 下后台新建只读放行/写类型拒收，以及经 `SessionTasks::run_async` 驱动后台短握手立即退出计数且调用方 drop 时由 `SessionTools::shutdown()` 排空的回归验证；同时在 `contracts.rs` 显式引用 `SpawnStatus::BackgroundStarted` 契约变体（依据计划 T2 与 §3 第 3 行）。 | `arbitrate-tools` `tests/agent_tool.rs` 20/20、`tests/contracts.rs` 1/1 通过，第 2 轮独立复核确认闭环 |

- **未解决 P0/P1**：无
- **延后 P2**：无（第 1 轮发现的 6 项 P2 加固已同期修复并通过第 2 轮复核：`recover_notices` 固定 `start_gen` 防切会话竞态、`missing_session_cancel` 补测后台续作路径、`recover_notices_12_cases` 补验 `resumed_from` 脚注、`session.rs` 移除未用 `notifier_id`、`cache.rs` `deadlock_workload` 纳入 `cumulative_with_cost()`、`subagents.rs` 补跨进程真实 D08 锁探针与多硬链接/损坏盘面回归及修正 `docs/plans/m4-orchestration.md` 失效锚点）
- **本次未完成改动与清理情况**：无未完成改动，无残留临时文件。

## 验证结果

在 macOS arm64、Rust `1.90.0 (1159e78c4 2025-09-14)` 上针对最终基线 `528623cfd6f236dd29defe6db6a8075aa1eea5f24776f18622424692d2a04c0a` 验证通过：

| 检查 | 命令与范围 | 结果 |
| --- | --- | --- |
| 格式与 diff 空白检查 | `cargo fmt --check --all`、`git diff --check` | 通过（退出 0） |
| 静态检查 | `cargo clippy --workspace --locked -- -D warnings` | 通过（退出 0，0 告警） |
| 依赖图门禁 | `cargo test --locked --test dependency_graph -- -q`、`cargo test --locked --all-features --test dependency_graph -- -q` | 通过（默认与全特性各 9/9） |
| 全工作区测试（9 个 crate） | `cargo test --workspace --locked -- -q` 执行前 7 个 crate（根 `arbitrate`、`arbitrate-agent`、`arbitrate-core`、`arbitrate-deepseek`、`arbitrate-llm`、`arbitrate-state`、`arbitrate-surfaces`）全部通过（**1,429 passed; 0 failed; 8 ignored**），在未改动的 `arbitrate-tools/tests/bgjob.rs` 因长跑期系统休眠遇 1 次瞬态 `exit_code: 9` 中止；随后于同一最终基线完整补跑 `cargo test -p arbitrate-tools --locked -- -q`（**284 passed; 0 failed; 0 ignored**，含 `bgjob.rs` 10/10、`agent_tool.rs` 20/20、`contracts.rs` 1/1、`plan_mode_tools.rs` 4/4、`registry_tools.rs` 13/13、`worktree_tools.rs` 13/13）与 `cargo test -p arbitrate-tui --locked -- -q`（**221 passed; 0 failed; 0 ignored**，含 `agents_panel.rs` 10/10、`commands.rs` 14/14、`contracts.rs` 4/4） | 通过（9 个 workspace crate 合计 **1,934 passed; 0 failed; 8 ignored**） |
| 冻结计划与资产完整性 | 复算 Plan 3 第 1–157 行规范化 SHA-256 为 `df8630205e75c17a5da986722fdada1cb56a88ea0fd26cc498c5b7274074eb73`；`git status -s` 确认零改动 `Cargo.toml`/`Cargo.lock`/冻结资产/`tests/fixtures/*`/`.github/*` | 通过 |

- **本地代码评审结论**：**通过**（无未解决 P0/P1）。

## 独立全量复评（2026-12-26）

本次按 `docs/workflows/code-review.md` V1.2 重新覆盖 T1–T8 和 §4 验收要求。第一轮按锁定版本静态核对设计、实现、同包测试、调用方与交付边界，第二轮复核完整范围及以下修复。上轮 34 个文件的校验值和冻结计划校验值均已在修改前复算一致。复评未改变计划及其评审状态。

| 编号 | 级别 | 复现与修复 | 回归证据 |
| --- | --- | --- | --- |
| M4-3-C06 | P1 | 两次并发启动可重复追加同一孤儿终态。存活探针仍在锁外，取得项目写锁后在同一索引句柄复核一次，仅批量追加仍活跃的候选。 | `arbitrate-state/tests/subagents.rs` 的 `concurrent_reconciliation_appends_one_orphaned_event`，修复前两次写入，修复后仅一次且无冲突诊断。 |
| M4-3-C07 | P1 | 其他进程持有索引写锁时启动会无限等待。仅启动协调改为最多约一秒争锁，失败走诊断通道并保留记录。根 CLI 在恢复后、进入交互或无界面分发前复核取消。 | `reconciliation_times_out_when_project_index_lock_is_held`，验证持锁期间能返回且不误写终态。 |
| M4-3-C08 | P1 | 转录先发布、完成事件未提交时，重启可能续作已判孤儿的记录。管理器仅允许 `Completed` 进入续作，拒绝时给出状态和路径。 | `continuation_short_sid_status_gates_and_plan_analyze` 先复现成功续作孤儿，再验证前后台均返回 `unknown_session` 且零索引写入。 |
| M4-3-C09 | P1 | 持久化创建期间取消仍会切换父会话。复核取消后在新会话独占锁内清理刚创建的头，保留原会话。 | `cancel_after_new_header_publication_keeps_the_original_session`，旧实现返回切换成功，修复后返回取消并保留原 ID。 |
| M4-3-C10 | P1 | 旧会话结束钩子期间可启动新代次的后台子任务。准入守卫延续到父 ID、策略和计费切换结束。后台准入核对起始代次并在计数锁内读取父 ID，二次复核与注册同锁，旧父锁释放后才向排空等待者发布零值。 | `reset_for_new_preserves_bg_on_cancel_and_drains_without_marking_notified_for_resume` 在 SessionEnd 中复现旧父启动成功，修复后拒绝请求且新会话仍能派生。另核对握手、并发排空和旧父锁测试。 |
| M4-3-C11 | P1 | 调用方预注册通知器会被子代理继承并消耗父通知。注册表按钩子继承属性过滤所有父通知器，支持任意注册名，普通钩子仍继承。 | `hook_order_bg_notifier_before_shell_runner_and_child_hook_isolation`，旧实现待投递数降至 0，修复后保留 1 条直至父轮提交。 |

补充生产唤醒回归 `installed_channels_coalesce_manager_backfill_and_wake_on_delivery`，验证真实 `Channels` 和管理器的回填信号合并及消费后再次唤醒。重启回填按宿主启动顺序在首轮前运行，不与在线消费并发。通知器排除采用 `clone_for_subagent` 实现计划中的按注册项排除语义，避免依赖单个预先已知的 HookId。

### 复评验收结论

- 最终实现和契约共 35 个文件（含新增 `hooks/registry.rs` 的修改），按上方命令在实现提交上复算，SHA-256 为 `969e06ce408cf32715882fd1912b05e119a3a29a8229da51971ba34853b7ef4a`。计划正文复算仍为 `df8630205e75c17a5da986722fdada1cb56a88ea0fd26cc498c5b7274074eb73`。
- macOS arm64，Rust 1.90.0。定向检查通过，包括 core 缓存 33 项、state 会话 25 项与子代理 39 项、agent 后台管理单测 19 项、会话专项 3 项及 CLI 宿主唤醒测试。初次 state 两个跨进程辅助程序就绪超时，原超时与断言未调整，定向复测及全工作区均通过。
- `cargo fmt --check --all`、`git diff --check`、`cargo clippy --workspace --locked -- -D warnings`、`cargo test --locked --all-features --test dependency_graph -- -q`（9 项）均退出 0。`cargo test --workspace --locked -- -q` 一次完整通过，含默认依赖图和计划专项目标，1,938 项通过，0 失败，8 项忽略（不重复累计 14 次辅助进程结果）。
- 独立完整评审 2/3，未解决 P0/P1 为零。无新增延后项。未修改 CI 配置、依赖、冻结资产、旧数据边界或 M3 手测安排。实现提交的三平台原生验证与 PR 检查另行跟踪。

### 三平台 CI 定向修正

- M4-3-C12（P1）。实现 `a7e1e4b` 的推送运行 `51952707457` 中 Linux、macOS 通过，Windows 的 `cli_tui` 在 `reviewer overrides` 路径断言处失败。实际输出为 Windows 原生分隔符。改用 `Path::join` 逐段构造相同的预期后缀，继续核对用户级定义路径和覆盖提示。
- 仅此集成测试的期望路径构造有变。macOS 重跑完整 `cargo test --locked --test cli_tui -- -q` 14/14 通过，格式与差异检查通过。产品代码、其余测试、工具链和配置无变化，沿用上轮其余本地证据。修正后的实现校验值为 `9030bd4b2cebfa3982fd5eaf6c76e3a8875f11191bb40333ffb8f58d3ad25a7f`，最终原生结果见归档。
