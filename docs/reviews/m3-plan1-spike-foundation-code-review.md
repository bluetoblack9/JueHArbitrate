# Code Review Status

- 状态：**已通过**（2026-12-17）
- 目标计划及冻结基线：[2026-12-16-m3-plan1-spike-foundation.md](../superpowers/plans/2026-12-16-m3-plan1-spike-foundation.md)（`r3`，正文 1–328 行 SHA-256 `7383b60fe4e28806503b3d88d5a173bd4af94b0e29953a4d5fc96cf222bcd3aa`，已核验未变更）
- 实施前基线及当前代码基线：
  - 实施前基线：`main @ a372cffe8906bee1480bc2c952bc496da65063f2`
  - 完整评审基线为 `7ae0e0c25397ba09852f3cfb863979a5cf93aca6`。增量评审从 `feat/m3-plan1-spike-foundation @ a9216bfd0733a00c4ccd48742d1f733fd9c077f4` 的干净工作区开始，两者仅相差本记录。后者的 push CI `49953426625` 三平台通过。
  - 最终验收代码基线为 `ff800f534ede340888f8681da5a49ff87117bb69`，相对增量起点仅修改了 `crates/arbitrate-agent/src/session.rs` 和 `crates/arbitrate-agent/tests/session_runtime.rs`。以 `git diff --binary a9216bf ff800f5 -- crates/arbitrate-agent/src/session.rs crates/arbitrate-agent/tests/session_runtime.rs | shasum -a 256` 校验，结果为 `b55c76b230693c87e98b83c1a9c04824de89c4f9f1b455c0ab7e703eb3c0577d`。本记录不纳入代码基线。
- 本次阶段：增量评审
- 常规预算：完整评审 3/3，首次增量评审 2/2
- 本次实际轮次：第 1 轮依据新增的取消时序用例复现并修复 Task 5 的三个 P1。第 2 轮复核持久化与内存路径、发布前后回调、预测落盘和终端退出，执行最终门禁。其余范围继承完整评审证据。 推送后按 CI 证据修正新增测试的 Windows 文件锁检查。
- 完整评审覆盖及复核：已完成（Tasks 1–6 全范围覆盖，含强制第二轮及修复后第三轮独立复核）
- 任务与验收覆盖（上游锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`，完整映射见计划文档底部「实施覆盖与本地验收记录」）：
  - **Task 1（S4a）**：M3 §M3.0、`tests/dependency_graph.rs`、CI → `Cargo.toml`/`Cargo.lock`、`crates/arbitrate-{core,tui}/Cargo.toml`、`tests/dependency_graph.rs` → `dependency_graph --all-features` **9/9 通过**（含 C-sys 合成反例、`arbitrate-tui` 禁止依赖 `arbitrate-surfaces`、`core`/`state` 纯度校验）。
  - **Task 2（S1 + S3）**：`internal/tui/{run,update_agent,chunk_test,approval_test,render_test}.go`、`src/cli/headless.rs` → `crates/arbitrate-tui/src/{terminal,elm,loop_driver,ports,test_driver,lib}.rs`、`examples/inline_spike.rs`、`.github/workflows/ci.yml` → `inline_loop` **7/7**、`contracts` **1/1**、`inline_spike --smoke` **exit 0**（覆盖动态 Inline 高度锚定、resize 缩扩、围栏分块、背压合流、中断/关闭解阻塞、同线程重入与跨线程恢复、隔离进程 panic hook、M4 预留槽）。
  - **Task 3（S2）**：M3 §M3.0、`internal/tui/view.go`、`docs/pitfalls.md` → `crates/arbitrate-tui/src/markdown.rs`（方案 A：`pulldown-cmark 0.13.6` + 零外部依赖纯 Rust 词法高亮 + `unclosed_fence`）、`docs/DECISIONS.md` `D21` → `markdown_spike` **7/7**（含 2 份人工审阅 `insta` 快照 `dark_80_composite` / `light_40_narrow_wrap`；release 增量 `13.85s`，`inline_spike` 体积 `1,908,864` 字节 / `1.8 MiB`，未触发方案 B `syntect`）。
  - **Task 4（S4b）**：`internal/pathop/{pathop_common,pathop_test}.go`、`cache.rs` → `crates/arbitrate-core/src/{pathop,cache}.rs`、`src/cli/install.rs` → `pathop` **22/22**、`cache` **31/31**、`cli_install` **6/6**（UNC `\\server\share` 保护 + `regex-syntax` 非土耳其语 Unicode C+S 简单折叠判等 + `Tracker::reset` 跨 `Arc` 原地复位）。
  - **Task 5（S4c）**：`internal/tui/commands_test.go`（`TestNew`/`TestBranch`/`TestCompact`）、`mode_test.go`、`update_agent.go`、`cmd/seek/main.go` → `crates/arbitrate-state/src/session/store.rs`（`create_committed_at`）、`docs/m2-state-schema.md` §2.5、`crates/arbitrate-tools/src/tools/{skill,plan/artifact,snapshotter,bash,write,edit,session,mod}.rs`（`DynamicSessionSlots`）、`crates/arbitrate-agent/src/{agent,plan_bridge,hooks/shell,session}.rs` → `arbitrate-state` lib **162/162** + `session` **25/25**、`dynamic_slots` **5/5**、`snapshotter` **7/7**、`session_runtime` **24/24**（含 D10 `--no-save` 三目录双基线零落盘及 DeepSeek 异步无锁预测）。
  - **Task 6（S4d）**：`internal/tui/commands.go`、`src/cli/{args,subcommands/*}.rs` → `src/cli/args.rs`（`parse_leaf_to`/`parse_leaf_with_to`）、`src/cli/subcommands/{mod,memory,hooks,skill}.rs`（`run_with_io`/`run_captured`） → `cli_subcommands_buffered` **4/4**（含 `Send` 断言与 `--nocapture` 真实标准流零泄漏验证）、`cli_skill` **8/8**、`cli_subcommands` **9/9**、`cli_contract` **9/9**。
  - **偏差与延后归属**：沿用 M3 §4 与 D08/D10；TUI 主产品接线、输入编辑、命令分派及 M4 编排按计划 §0 归属 Plan 2–5 及 M4，本阶段未提前实施。
- 重写边界：
  - **零 Go 依赖**：变更文件、`Cargo.toml`/`Cargo.lock`、`tests/dependency_graph.rs` 及 `.github/workflows/ci.yml` 均无 Go 工具链、Go 二进制或本地 Seek 运行时依赖；全部构建与测试在纯 Rust 工作区完成。
  - **旧数据隔离与协议保留**：继续严格使用 `~/.arbitrate` 与 `.arbitrate`，无 `.seek` 回退；保留 `SEEK_*` 环境变量与协议标识。
  - **冻结资产与 M2 CLI 边界**：`git diff --exit-code a372cff -- assets/webfrontend.html assets/LICENSE assets/NOTICE tests/fixtures/events src/cli/mod.rs src/cli/headless.rs` 返回 exit 0（零字节改动）。
  - **依赖图与 C-sys 边界**：`crossterm@0.29.0` 未启用 `event-stream`；工作区无 `onig_sys`/`x11`/`wayland-sys`/`libz-sys`/`openssl-sys` 依赖。
- 已解决 P0/P1：
  - **A-P1-1（P1，Task 2）**：`recreate_inline_viewport` 调用 `terminal.clear()` 后未恢复光标到 `viewport_top`，且未从 `get_frame().area().height` 回写 `viewport_height`，导致动态高度增减时 Inline 区域漂移。修复于 `crates/arbitrate-tui/src/terminal.rs:407-434`；验证于 `crates/arbitrate-tui/tests/inline_loop.rs:73-133`（精确行锚定与零滚动区污染断言，通过）。
  - **A-P1-2（P1，Task 2）**：`RestoreCoordinator` 在同线程恢复步骤 panic 触发 panic hook 重入时通过 `Condvar` 自死锁。修复于 `crates/arbitrate-tui/src/terminal.rs:69,133-175`（`RestorePhase::Restoring(ThreadId)` 同线程直接返回、跨线程继续等待）；验证于 `crates/arbitrate-tui/tests/inline_loop.rs:1191-1313`（通过）。
  - **A-P1-3（P1，Task 2）**：`LiveStreamChunker::push_delta` 跨分片输入（如 `"``"` + `"`rust\n"`）可能撕裂围栏头或行中截断，且超限分支在前缀渲染为空时返回 `Some(vec![])` 却不缩减缓冲。修复于 `crates/arbitrate-tui/src/terminal.rs:582-685`；验证于 `crates/arbitrate-tui/tests/inline_loop.rs:351-406`（通过）。
  - **A-P1-4（P1，Task 2）**：终端缩小到低于 `viewport_height` 后再恢复放大时，`self.viewport_height` 仍为旧值导致未重建 Inline 视口。修复于 `crates/arbitrate-tui/src/terminal.rs:407-415`；验证于 `crates/arbitrate-tui/tests/inline_loop.rs:153-171`（通过）。
  - **A-P1-5（P1，Task 2）**：`BatchProgress` 保存在共享 `ChannelBatchAskAdapter` 槽位中，无法在纯 Elm 模型中隔离并发/排队批次。修复于 `crates/arbitrate-tui/src/elm.rs:59-94`、`crates/arbitrate-tui/src/loop_driver.rs:20,275-327`（迁移至 `PendingBatchAsk.progress`）；验证于 `crates/arbitrate-tui/tests/inline_loop.rs:674-732`（通过）。
  - **A-P1-6（P1，Task 2）**：事件循环关闭时在排干 `active_turn.events` 之前未先释放审批/提问接收端，导致阻塞在回调中的工具无法通过通道断开唤醒。修复于 `crates/arbitrate-tui/src/loop_driver.rs:528-543`；验证于 `crates/arbitrate-tui/tests/inline_loop.rs:821-863`（通过）。
  - **A-P1-7（P1，Task 3）**：Markdown 渲染器允许 `\t`/`\r`/`\n` 透传到 `Span`（代码块制表符、多行 HTML、表格单元格），破坏终端列宽计算。修复于 `crates/arbitrate-tui/src/markdown.rs:271,276,305,504-513,569-581,601-606`；验证于 `crates/arbitrate-tui/tests/markdown_spike.rs:433-496`（通过）。
  - **B-P1-1（P1，Task 5）**：`sync_parent_before_switch` 在 `save_atomic_at` 失败后未回滚已写入内存的元数据，导致重试时误判 `dirty == false` 而静默跳过落盘。修复于 `crates/arbitrate-agent/src/session.rs:1113-1170`；验证于 `crates/arbitrate-agent/tests/session_runtime.rs:2390-2416`（通过）。
  - **B-P1-2（P1，Task 5）**：`fork_session` 集成测试手工构造了独立 `artifact::Writer` 而未通过 `SessionBuilder` 接线的 `propose` 工具验证动态 `session_id`。修复于 `crates/arbitrate-agent/tests/session_runtime.rs:1394-1423`（真实派发 `propose` 并校验落盘计划文件含 `child_id`，通过）。
  - **B-P1-3（P1，Task 5）**：`history_snapshot()` 未守卫 `ledger.failed`，且缺少失败落盘回滚、活跃流拒绝、真实异步非阻塞 `Predictor::suggest` 与 `should_predict` 负向门控测试。修复于 `crates/arbitrate-agent/src/session.rs:636-694` 及 `crates/arbitrate-agent/tests/session_runtime.rs:1735-2091,2418-2545`（通过）。
  - **R2-P1-1（P1，第 2 轮发现，Task 5 测试）**：`record_prediction_rejects_stale_results` 的异步 mock HTTP 服务器仅单次 `read(16384)` 且未解析 `Content-Length` / `shutdown`，在 TCP 分包或 Windows Winsock 下会死锁或触发 RST。修复于 `crates/arbitrate-agent/tests/session_runtime.rs:1964-2035`；第 3 轮复核确认并通过 `session_runtime` 21/21。
  - **R2-P1-2（P1，第 2 轮发现，Task 2 测试）**：`select_loop_backpressure_and_m4_wake_stub` 在快机器上未等待 `ticks >= 1` 即退出，且 `150ms` 取消定时器在慢 CI（如 Windows debug）下可能提前中断。修复于 `crates/arbitrate-tui/tests/inline_loop.rs:873-1022`；第 3 轮复核确认并通过 `inline_loop` 7/7。
  - *附记：第 1–2 轮同步修复了全部 8 项 P2（`A-P2-1` 窄屏缩进换行、`A-P2-2` Rust 原始字符串/字符字面量与 Bash/TOML 单引号高亮、`B-P2-1` `create_committed_at_with` 内存前置校验、`B-P2-2` `reset_for_new` 取消与父元数据同步、`B-P2-3` `hooks.rs` `average_duration` 迁入 `spawn_blocking`、`B-P2-4` 真实回调/活跃流/失败续作测试、`R2-P2-1` 128 队列轮询等待）及 2 项 P3（`B-P3-1` `m2-state-schema.md` §2.5、`R2-P3-1` 代码块中段 `\r` 清理）。*
  - **I1-P1-1（Task 5）**：准备检查点期间取消 `/compact` 或 `/new`，旧实现仍会切换会话。`SessionRuntime::{apply_compact_summary,reset_for_new}` 在存储线程开始发布或内存交接之前复查取消。用例 `cancellation_during_checkpoint_preparation_preserves_the_active_session` 验证两种存储模式中的身份、历史、用量、文件及持久模式旧锁。
  - **I1-P1-2（Task 5）**：新会话发布后，旧 SessionEnd 触发的取消会传给新 SessionStart，导致响应取消的启动钩子跳过工作。`reset_for_new` 在交接阶段对两个钩子均不传入取消信号。用例 `cancellation_after_publication_cannot_interrupt_new_session_start` 验证新身份恰好启动一次。
  - **I1-P1-3（Task 5）**：预测提交排队时取消仍会更新文件及内存。`record_prediction` 在阻塞线程开始保存前复查取消，保存成功后才附加预测。用例 `cancellation_while_prediction_waits_for_writer_discards_the_result` 通过占用唯一的阻塞线程验证文件和历史均无变化。
  - **CI-P1-1（Task 5 测试）**：`0319f8c` 的 CI `49972136926` 在 Linux 和 macOS 通过，Windows job `154032729879` 中两个新增用例在 `snapshot_tree` 读取活动 `.lock` 时遇到系统错误 33。`session_runtime.rs` 的 `snapshot_only_active_session` 逐字节比较 `.jsonl`，核验目录项、空锁文件元数据和竞争写入者被拒绝。内存模式断言未创建会话目录。原有 D10 全目录快照保持不变。本地 24 项通过，修正提交的 Windows 原生 CI 已通过。
- 未解决 P0/P1：无
- 延后 P2：无（仅保留 1 项非阻塞 P3 观察项：`R2-P3-2` `RestoreCoordinator::enter_raw_mode` 仅在启动阶段单线程调用，无需改动）
- 本次未完成改动与清理情况（如适用）：无
- 本地复跑时，既有 `bgjob::foreground_head_tail_preservation_65k_overlap_and_128k_burst` 一次报告子进程退出码 9、输出为空。单例和随后完整门禁均通过，未复现，原因未确认。该目标及其实现与实施前基线一致，未更改断言。
- 本次增量评审的本地验证结果如下。历史问题中的行号和测试数对应完整评审时的基线。

| 检查项 | 命令与范围 | 环境 | 状态 | 关键证据 |
| --- | --- | --- | --- | --- |
| 格式检查 | `cargo fmt --check --all` | macOS `aarch64-apple-darwin`, `rustc 1.90.0` | **通过** | exit 0 |
| 编译与静态检查 | `cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` 和 `cargo clippy --locked -p arbitrate-agent --test session_runtime -- -D warnings` | macOS `aarch64-apple-darwin` | **通过** | 去掉测试中已填全字段的 `Usage` 多余默认值后，全部 exit 0，0 warnings |
| 依赖图门禁 | `cargo test --workspace --all-features --locked --test dependency_graph -- -q` | macOS `aarch64-apple-darwin` | **通过** | 9 passed, 0 failed |
| TUI 与 Spike 验收 | 工作区测试中的 `arbitrate-tui` + `cargo run --locked -p arbitrate-tui --example inline_spike -- --smoke` | macOS `aarch64-apple-darwin` | **通过** | `contracts` 1/1、`inline_loop` 7/7、`markdown_spike` 7/7、`inline_spike: smoke ok (committed=3)`。本机 PTY 下 Ctrl+C、SIGINT、SIGTERM 均正常退出并恢复终端 |
| 会话事务与回调验收 | `cargo test -p arbitrate-agent --test session_runtime --locked -- -q` 及 `cargo test --workspace --locked --test session_runtime -- -q` | macOS `aarch64-apple-darwin` | **通过** | 24 passed, 0 failed。三个新增回归用例均先在修复前失败，修复后通过 |
| 全工作区测试门禁 | `cargo test --workspace --locked -- -q` | macOS `aarch64-apple-darwin` | **通过** | exit 0。主测试汇总 1342 通过、0 失败，未重复计入子进程。6 项显式忽略为 fixture 清单与 Unicode 表生成器及 4 项手动在线测试 |
| 冻结正文与资产校验 | `sed -n '1,328p' ... \| shasum -a 256`；`git diff --exit-code a372cff -- assets/... tests/fixtures/events src/cli/{mod,headless}.rs` | macOS `aarch64-apple-darwin` | **通过** | SHA-256 一致；冻结资产与 M2 CLI 零变更 |
| 修复提交的三平台 CI | Linux 依赖审计、musl 静态构建、`readelf`、`--smoke`、Windows 原生构建及三平台工作区测试 | GitHub Actions | **通过** | `ff800f5` 的 push CI `49977542766`，详见[归档](../archive/m3-plan1-spike-foundation/README.md) |

- 本地代码评审结论：**通过**
- 已更新[迁移记录](../MIGRATION.md#32-m3)并归档。PR 检查和合并签收按仓库集成流程单独跟踪。
