# M2.2（下）Plan 5 代码评审记录

**本地代码评审已通过。** 依据[代码评审流程](../workflows/code-review.md)完成完整评审 3/3 轮，首次增量评审 1/2 轮。完整评审检查实现与测试、复核全部维度及修复影响、补齐真实进程验证并执行最终门禁。增量评审仅核查 Linux CI 暴露的 MCP 测试夹具问题和关联验证。

## 验收基线

- [Plan 5 r6](../superpowers/plans/2026-12-10-m2-plan5-tools-mcp.md) 冻结于 `16395a9e46c856f5cf39a902c8714b619f41db7f`。后续仅追加实施覆盖，冻结正文未变。
- 实施前为 `efbdf41765053f5a2f142359ffc46e2fb010e621`，本轮从 `c5a797bb84ba4aa5059bfe8ee10788176b1bbeea` 开始。产品修复为 `0f578f9291fbf36c9d996f87f59bd0d949335986`，含 CI 夹具修复的最终代码与测试为 `ffb61789c0a86e75f89f95bea70da0cb6e14b132`。
- 按 `UPSTREAM-REFERENCE.local.txt` 定位本地 Seek，静态核对锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 的源码、同包测试及 PRD。验收用 Rust 测试、临时目录、回环服务和 Rust `mcp-mock`。

## 覆盖与边界

逐项映射见冻结计划的上游行为锚点、[实施覆盖](../superpowers/plans/2026-12-10-m2-plan5-tools-mcp.md#plan-5-实施覆盖)和[测试矩阵表 1](../m2-test-matrix.md)。复核了设计与功能等价、调用链、权限与取消、数据一致性、资源回收、集成影响和验收断言。以下工具层套件均在本机工作区测试中通过。

| 本地 Seek 锚点 | 任务与 Rust 实现 | 验收证据 |
| --- | --- | --- |
| `internal/tools/{read,grep,listdir,write,edit}`、`internal/checkpoint` | F0–F2 的权限、观测、文件修改和快照适配 | `file_reads`、`file_writes`、`snapshotter`，含 #4 写入失败与恢复 |
| `internal/tools/{bash,monitor,git,references}`、`internal/bgjob` | P1–P2 的受控启动、作业回收、仓库查询和引用 | `permission`、`shell_jobs`、`bgjob`、`git_tool`、`references_tool`，含 #9 拒绝后无启动 |
| `internal/tools/{webfetch,websearch,think,fimcomplete,askuser,propose,plan,skilltool,skillinstall,memorytool}` | N1–N2、S1–S3 的网络读取、模型工具、交互、技能与记忆 | `webfetch`、`deepseek_tools`、`ask_user`、`plan_mode_tools`、`plan_snapshot`、`skill_tool`、`skill_install_tools`、`memory_tools`，含 #5 发布与重放 |
| `internal/mcpconfig`、`pkg/mcp`、`internal/tools/mcptool`、`docs/prd/feature-mcp-client.md` | B3 配置授权、stdio 客户端、命名、提示优先级和派发 | `mcpconfig`、`mcp_client`、`registry_mcp`、`mcp_client_stdio` |
| `cmd/seek/main.go`、`cmd/seek/tools_flag_test.go`、`internal/tools/streaming_invariant_test.go` | I1–I2 的 `tools/session.rs` 和注册表 | `registry_tools`、`mcp_client_stdio`，含 #2 工具层无自动写入、#10 的 24 项注册、白名单裁剪和冻结 |

核对了本批依赖图、构建与测试入口、子进程和 CI。未引入 Go 源码、工具链、运行时或对本地 Seek 的执行依赖。本机 `command -v go` 未找到命令。产品入口为 `arbitrate`，保留 `SEEK_*` 与协议名，未增加旧目录发现或旧配置、数据兼容。冻结资产、`callbacks.rs`、`spawner.rs` 和 Schema §6/§8 与实施前一致。

按冻结计划，Agent 回调、持久信任库和系统提示由 Plan 6 接入。真实 CLI 的白名单退出码、信任交互、三目录无自动写入、续作及产品 trampoline 由 Plan 7 验收。本批未将这些端到端项计为通过。

## 问题处理

| 编号 | 触发条件与修复 | 回归证据（通过） |
| --- | --- | --- |
| P1-01 | 限定子目录搜索时输出丢失目录前缀。`tools/grep.rs` 分离匹配路径和供 `read` 使用的显示路径。 | `scoped_grep_returns_paths_read_can_open` |
| P1-02 | 独占创建被拒后残留待定快照，阻止重试。`permission.rs` 与 `tools/snapshotter.rs` 区分确定未创建和结果不明，仅在确认前态时撤销捕获。 | `refused_exclusive_create_cancels_capture_and_allows_retry`（Unix 非特权），另核对写入后终结失败仍保留待定记录 |
| P1-03 | 调用方放弃等待后阻塞任务可能脱离会话，关闭后仍能写文件。`cancel.rs`、`tools/session_tasks.rs` 和 `tools/session.rs` 跟踪写入、编辑、技能操作与 Bash 启动，传递取消、等待收尾并回报未送达的结果。 | `shutdown_rejects_new_file_changes`、`abandoned_write_waiting_for_checkpoint_is_drained_by_session`、`dropped_waiter_still_reports_actual_result_at_shutdown` |
| P1-04 | I1 缺少真实进程断言。`src/bin/mcp-mock.rs` 按需记录 PID，`tests/mcp_client_stdio.rs` 核实白名单拒绝后的进程回收和并存会话独立关停。 | `invalid_session_whitelist_closes_and_reaps_discovered_stdio_server`、`concurrent_sessions_own_independent_stdio_connections_and_shutdown` |
| P1-05 | `dbe58b3` 的 PR CI 任务 `150675477991` 在 Linux 启动刚复制的可执行文件时收到 `ETXTBSY`，stdio 套件 6 通过、1 失败。`tests/mcp_client_stdio.rs` 的 Unix 夹具改为链接 Cargo 已构建的程序，消除对可执行副本的写入。保留相对路径、PATH 筛选与发现断言，Windows 沿用复制。 | `scripted_discovery_and_dispatch_use_real_stdio` 及同套件全部用例，本机 7 线程并发和工作区复跑均通过 |

未解决 P0/P1、未完成改动和待清理项均无。

**P2-01，macOS 后台作业偶发空输出。** 修复前首次全量测试中，`bgjob.rs:406` 的 `four_concurrent_process_jobs_have_independent_pipe_eof` 返回 Exited 但输出为空，该套件 9 项通过、1 项失败。按 I2 单独复跑及随后 6 次重复均通过，整套 `bgjob` 连续 3 次通过，最终代码的单例与工作区也通过。尚未定位原因，保留风险记录，不推定与早期归档的信号事件同源。

## 本机门禁

macOS arm64，Rust 1.90.0。以下最终命令退出码均为 0。一次受限环境运行因 HTTP 替身无法绑定回环端口而失败，允许回环访问后完整重跑。

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --check --all`、`git diff --check efbdf41 HEAD`、`cargo check --workspace --locked` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-tools --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --workspace --locked -- -q` | libtest 累计 1072 项通过（含子进程），0 失败，5 项按配置忽略，另有 `sandbox_trampoline` 通过 |
| `cargo test --locked --test dependency_graph --all-features -- -q`、`cargo test -p arbitrate-tools --locked --test contracts -- -q` | 分别通过 8 项、1 项 |
| `cargo test -p arbitrate --locked --test mcp_client_stdio --test mcp_mock_selftest -- -q` | 分别通过 7 项、6 项 |
| `cargo test -p arbitrate --locked --test mcp_client_stdio -- --test-threads=7 -q` | 夹具修复后 7 项通过 |
| `cargo test -p arbitrate-tools --locked --test bgjob four_concurrent_process_jobs_have_independent_pipe_eof -- --exact` | 通过 1 项 |

Windows 交叉检查未执行，本机只安装了 macOS arm64 目标。三平台原生结果见[交付归档](../archive/m2-plan5-tools-mcp/README.md)。

## 合并前增量复核

增量第 2/2 轮通过。`ffb6178..5ba1752` 仅更新迁移索引、归档和本记录，冻结计划正文、实现和测试均未变化。复核 Unix 夹具后，本机按上述命令重跑 MCP stdio 七线程测试（7/7）和 P2-01 单例（1/1），均通过。沿用相同实现的全量门禁，P2-01 仍保留。分支 CI `48989717774` 和 PR CI `48989722001` 的三平台任务全部通过。

PR #16 已合入 `main`，合并提交为 `d5add6f1cef87c41cb7599f0e6563ba8a238fab5`。合并树与 `5ba1752` 一致，历史包含验收实现 `ffb6178`。合并后 `main` 的 CI `48992165940` 在 Linux、macOS 和 Windows 均通过。
