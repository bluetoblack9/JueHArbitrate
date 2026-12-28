# M4 Plan 4 代码评审记录

2026-12-28 正式完整评审和后续独立全量评审均已本地通过。下方保留实施时的原始证据，验收以独立全量评审的最终工作区基线为准。

## 开发阶段的范围与基线

- [执行计划及行为覆盖](../superpowers/plans/2026-12-27-m4-plan4-goal-autopilot.md#3-行为覆盖记录)覆盖 T1–T9、G1–G2、A1–A3、C1–C2、S1 和 U1–U2。进度还原后冻结摘要为 `03c13e900d273154ad3e61cbb0c950c1cb933858aee1a27933468fc2977230ec`。
- 实施前为 `2d6aa0278c81504b39e95541bf473566f02ba75c`。对 Git 相对 HEAD 的已跟踪变更及未跟踪新增 Rust 文件按路径排序，逐个拼接“文件 SHA-256、两个空格、相对路径、LF”，52 个文件合计 SHA-256 为 `931c29bef34e4eb3759d048f778dc3554fdad0939e14bb842f6d3d4f0f58c767`。
- 本地 Seek 锁定在 `cb27b90d2979f5f840526100b28ade586d034df9`，仅静态核对。未引入 Go 工具链、依赖、旧数据读写或迁移路径。Cargo 清单、锁文件和冻结资产未改动。
- 平台为 macOS arm64，使用仓库固定 Rust 1.90.0。测试使用本地回环、临时仓库和合成会话。未调用真实模型、发出外部通知或推送代码。

## 开发阶段的门禁及异常处理

| 检查 | 本地结果 |
| --- | --- |
| `cargo fmt --check --all` | 通过，含最终测试准备改动 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过，之后只改动两处集成测试准备及文档，默认 Clippy 目标未变 |
| `cargo test --locked --all-features --test dependency_graph -- -q` | 9 项通过，依赖关系未变 |
| `cargo test --workspace --locked --no-fail-fast -- -q` | 最终退出 0，1,989 项通过、0 失败、8 项按既有标记忽略。按未过滤的测试结果汇总，排除 14 次子进程内的重复单测 |
| 计划、文档与差异检查 | 计划摘要、19 处计划链接和 32 处配套文档链接通过，`git diff --check` 通过 |

1. 初次目标工作轮替身用纯空的结束消息触发生产重试，改用有效的纯工具调用覆盖空文本。计费替身按提供方实际输入上限计算命中数，另外用原始 token 桶验证超额命中和空模型。修正后相应测试通过。
2. 首次全工作区运行只有 `clipimage` 失败。单独测量刚编译的剪贴板替身，空操作首启用时 6 分 54 秒，再次启动用时 4 毫秒。仅在 macOS 的 `clipimage` 和 `cli_pathprompt` 测试准备阶段验证首次启动，实际操作时限、取消和清理断言不变。两目标共 18 项通过。此前 `cli_session_nosave` 的 MCP 等超时按原条件复跑，13 项通过。
3. 标准 `cargo test --workspace --locked -- -q` 复跑在 `references_tool` 的语言服务替身握手超时。相同二进制在首轮通过，未改代码单线程复测 6 项全部通过。最终采用上表的全工作区命令，保留所有目标的结果。

## 正式完整评审

- 按[代码评审规范](../workflows/code-review.md)执行。完整评审 2/3，增量评审 0/2，无后续排障阶段。首轮沿本地 Seek 的 `internal/goal`、`internal/autopilot`、`internal/tui`、`internal/session`、同包测试、`cmd/seek/main.go` 及编排设计核对，集中修复。第二轮基于修复后工作区复核计划符合性、设计与功能、实现正确性、集成回归、测试与验收。
- 比对范围为 `2d6aa02` 以来全部改动，含暂存、未暂存和未跟踪文件，排除本记录。沿用上面的摘要方法，评审前 59 个文件摘要为 `6057b3bd8c0d3fc8a9b158f91d06bdcbb08fb700ac8b7a2950a9f1ff709abd6e`。最终 59 个文件摘要为 `b9dbeeac29c5004c7d36416b77fef23a5bbba0517ba4d26959bc88aa548e5a2b`，其中 52 个 Rust 文件摘要为 `b9f0a66818fd05edb5f958130482bd1d933affb22919429f54c83ada83f4260c`。
- 覆盖映射见执行计划 §3。G1/G2 核对同一 worker、独立裁判、停止顺序及预算。A1–A3 核对拆分上限、有序报告、工具边界、前台回收和 Git 现场。C1/C2 核对参数、临时权限、恢复和通知。S1、U1/U2 核对持久头、写入回执、压缩及新会话、人工接管和取消。T9 核对调用方、权威文档及依赖。按 M4 §3.3 保留专用并发与临时授权，普通会话仍沿用原策略。
- 本地无 Go 命令，锁定的 Seek 仅作静态参照。新增及修改路径仅含 Rust 和文档。依赖图、清单、构建脚本、CI、安装发布路径和冻结资源没有引入其他输入。产品命令为 `arbitrate`，保留协议名和 `SEEK_*`。新增 `.seek` 路径只出现在隔离测试诱饵中。未改 Web 或安装流程，相关专项不适用。

### 已解决 P1

| 编号 | 影响及修复位置 | 验证 |
| --- | --- | --- |
| R1-01 | T5，`tools/src/worktree/autopilot.rs` 中自动暂存会把冲突当成已解决并生成合并提交。暂存和提交前确认无未合并索引或进行中的 Git 操作，提交后核对唯一父提交。 | `autopilot_commit_preserves_merge_state` 先复现 HEAD 改动，再核对未解决、已暂存和退出合并后仍有冲突的三种现场。 |
| R1-02 | T6，空仓库提前请求拆分并返回退出 0。同一模块的只读探针要求有可用的 `HEAD^{commit}`。 | `review_unborn_head_rejected_before_split` 验证退出 1、无报告、零模型请求、无会话目录。 |
| R1-03 | T3，`agent/src/autopilot/report.rs` 的短 SHA 和路径前各少一个空格。 | 对照本地 `report.go` 与 `TestReport_BodyEvidence`，修正 `report_evidence` 的逐字断言及 §3 A1 结果栏。 |
| R1-04 | T7–T8，`tui/src/goal.rs` 内排队清除可被新启动覆盖。已有清除等待落盘时拒绝替换。 | `review_clear_waiting_for_start_cannot_be_replaced` 覆盖延迟写、清除、重试启动失败及无残留。 |
| R1-05 | T7–T8，`agent/src/session.rs`、`src/cli/tui_session.rs` 和 `tui/src/goal.rs` 在分支准备时漏接取消、过早提示清除。发布前检查取消，切换失败向原会话写清除。切换已成功则按父头保留契约提示原会话 ID，不误写新头。 | `review_branch_cancel_during_checkpoint_keeps_parent_writable_for_clear`、`review_escape_during_switch_clears_only_if_parent_stays_active` 覆盖切换两侧及重读。 |
| R1-06 | C2，`tests/cli_unattended.rs` 和 `tests/support/host.rs` 补齐已提交工作轮后中断、恢复原权限和通知次数。 | `goal_canceled_during_judge_preserves_worker_for_ordinary_resume` 在裁判请求到达时取消，核对旧工作轮和普通轮各自的完整提示及越界拒绝。通知替身对重复调用报错，覆盖投递成功和失败。 |
| R1-07 | A2/A3，`agent/tests/autopilot_fleet.rs` 补齐 macOS 真实子 Bash 的隔离与取消证据。 | `unattended_shell_confines_worktree_writes_and_denies_loopback`、`in_flight_shell_cancel_reaps_process_and_preserves_checkout` 核对工作树写入、越界、禁网、进程退出与现场。 |
| R1-08 | A3/C2，8 路实测偶发仅 7 路启动。临时仓库复现 Git 读到另一工作树未写完的 `commondir`。`tools/src/worktree/mod.rs` 按管理器对 add 独占、list 共享，等待可取消。 | 同样的 20 组八路压力复测全部通过。常规 `autopilot_parallel_creation_in_a_fresh_repository` 核对 8 棵树及磁盘登记，`autopilot_runs_eight_children` 保留原 8 路同时执行屏障。 |

### 正式评审验证与结论

- macOS arm64、Rust 1.90.0。修复后 `cargo test --workspace --locked --test cli_unattended --test worktree_tools --test goal --test autopilot --test autopilot_fleet --test tui_session --test session_runtime --no-fail-fast -- -q` 共 8 个测试目标，102 项通过。工具层另跑 `cargo test --locked -p arbitrate-tools --lib autopilot -- -q`，含临时压力循环。新增普通恢复测试首次未计入 `agent.rs` 的模式和工作流提示，已按提示契约核对完整文本，两轮权限分别断言。
- `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` 与 `cargo test --locked --all-features --test dependency_graph -- -q` 均退出 0，依赖图 9 项通过。
- `cargo test --workspace --locked --no-fail-fast -- -q` 退出 0，1,998 项通过、0 失败，沿用既有 8 项忽略，排除 14 次子进程重复计数。含最终工具层 60 项单测。对照开发阶段记录，新增 9 项通过，无新增忽略。计划摘要、链接和 `git diff --check HEAD` 通过。
- **本地通过**。两轮覆盖完整，未解决 P0/P1、延后 P2、未完成改动均无。已清理临时压力循环，保留 8 路回归用例。原有工作区改动保留，未提交。管理器内的登记锁不约束外部 Git 进程。

## 独立全量评审

- 用户另行授权，首次正式评审结束并写入结论后启动。完整评审 2/3，增量评审 0/2，无其他阶段。重新核实本地 Seek 锁定提交及工作区、Rust 实施前基线、冻结摘要、9 项任务和 10 组验收映射。起点为正式评审结束时的 59 文件摘要 `b9dbeeac29c5004c7d36416b77fef23a5bbba0517ba4d26959bc88aa548e5a2b`。
- 首轮由另三名未参与首评的只读评审者分别从产品入口、生产任务执行和会话生命周期核查，主评沿本地上游、Rust 调用链和验收断言交叉核实，覆盖 T1–T9。第二轮在修复后复核计划、功能等价、正确性、集成及测试五个维度。逐项映射仍见执行计划 §3，冻结正文与计划评审状态不变。
- G1/G2 复核取消与停止优先级、工作历史前缀、计费与裁判分离。A1–A3 复核并行、取消回收、守卫和 Git 登记及提交证据。C1/C2 复核入口、恢复权限、无盘、通知和普通会话容量。普通 3 路限制由 `subagent.rs::concurrent_admission_kill_cancel_and_abandoned_waiter_settle_once` 的第 4 路拒绝断言覆盖。S1/U1/U2 复核账本提交前缀、失败重试、切换交接、手动输入和预测失效。T9 复核 CLI、M3/M4、决策和 Schema 文档、零 Go 依赖、旧数据隔离和资产边界。无新增契约偏差。

### 已解决 P1

| 编号 | 影响与修正 | 证据 |
| --- | --- | --- |
| R2-01 | T7/T8，清除回执晚到时，延后的会话切换抢先于已接收的人工消息，切换成功丢失消息，失败后队列滞留。`crates/arbitrate-tui/src/goal.rs` 等待人工队列排空，`src/update.rs` 在同一 crate 内阻止切换前发出预测。 | `manual_input_waiting_for_clear_runs_in_parent_before_deferred_switch` 先复现未产生 Prepare，修复后逐一核对压缩、分支、新会话的成功和失败，消息在原会话执行一次。 |
| R2-02 | U1，原例只验证停滞和轮次上限同时命中，不能独立证明停滞停止。`crates/arbitrate-tui/tests/goal.rs` 增加独立断言。 | `goal_stalls_only_after_three_consecutive_rounds_without_tools` 用 0、0、1、0、0、0 次工具调用验证计数重置、停止理由、徽章清除、空头写入且无续轮。 |

### 最终验证与结论

- 本地 macOS arm64、Rust 1.90.0。因 TUI 实现及测试变更重新运行 `cargo test --workspace --locked --test goal --test cli_tui --test tui_session --test commands --test contracts --test status --no-fail-fast -- -q`，9 个测试目标、77 项通过。最终 `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` 和 `cargo test --locked --all-features --test dependency_graph -- -q` 均退出 0，依赖图 9 项通过。
- `cargo test --workspace --locked --no-fail-fast -- -q` 退出 0，2,000 项通过、0 失败、8 项既有忽略，排除 14 次子进程重复计数。两次完整评审的忽略目标一致，无新增跳过。冻结核验、19 个计划链接、32 个配套链接及 `git diff --check HEAD` 通过。
- 最终工作区 59 文件摘要 `31d61be6bd8255708e17cfcbe73290204e8b4b76fc24b7e2c1ef209c120717ba`，其中 52 个 Rust 文件摘要 `45c316bd8dacceeb336ba9a764a31d5f358bd88458a5b3860df38cf321e4e1f2`。仅验收结果列与本记录在最终测试期间更新，Rust 输入与测试后复核一致。
- **本地通过**。无未解决 P0/P1、延后 P2、临时调试代码或未验证的半成品。未提交、未推送。

## 待集成与签收

三平台原生 CI、Linux Landlock 和 musl、Windows 原生行为、归档与 PR 均未执行。调度存储与唤醒由 Plan 5 负责，实际通知投递和定时执行由 Plan 6 负责。
