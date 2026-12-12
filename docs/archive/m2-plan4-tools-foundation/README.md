# M2.2（上）Plan 4 交付归档

本批交付 `arbitrate-tools` 底座（M2.2 B1）：协作取消与共享执行上下文、两阶段锚定句柄权限策略、单问/批量 AskUser 策略与校验、受控派发注册表与重复调用守卫、三平台沙箱能力矩阵与 Linux Landlock trampoline、单所有者可验证进程树清理与会话级后台任务管理、跨平台句柄绑定 `O(1)` 防盲写文件观测存储，以及轻量 LSP 客户端与统一批次关闭管理器。上游 Go 行为按 `cb27b90d2979f5f840526100b28ade586d034df9` 静态核对，验收使用 Rust 测试与合成 fixture。

- 实施基线为 `b9b0e9d018e6c372692507774c1319aee36c01a8`（远端 `main`）。功能分支为 `feat/m2-plan4-tools-foundation`。
- 冻结实现提交为 `bbe6800247d37d28e4123fe351d5b63223b986ba`。归档提交与实现提交的 CI 分别核对。
- [r17 计划原件](../../superpowers/plans/2026-12-07-m2-plan4-tools-foundation.md) · [上游测试与设计锚点对照](../../superpowers/plans/2026-12-07-m2-plan4-tools-foundation.md#行为覆盖记录上游测试与设计锚点--rust-验收用例) · [M2 阶段契约](../../plans/m2-headless-agent.md) · [验收矩阵](../../m2-test-matrix.md)

## 任务与回归证据

| 任务 | 实现提交 | Rust 验收覆盖摘要 |
| --- | --- | --- |
| 1．协作取消、共享上下文与两阶段权限策略 | `acefa83`、`5ab88b9`、`5d864ec`、`bbe6800` | [permission.rs](../../../crates/arbitrate-tools/tests/permission.rs) 22 项 + `cancel` 单测 1 项（4 偏好 × 2 工作流矩阵、工具分类、`PlanAnalyze` 放行与只读 bash、审批目标统一取自 `PreparedTarget::physical()`、单读锁原子校验 `cwd` 与 `cwd_generation` 防 ABA `reanchor`、UTF-8 安全截断与 `ApprovalRequest`、Unix `openat(O_NOFOLLOW)`/`O_SEARCH`/`O_PATH`/FIFO `O_NONBLOCK`/预写 `F_GETPATH` 与 `/proc/self/fd` 防替换、Windows `NtCreateFile`/`GetFinalPathNameByHandleW`/reparse point 校验、`CancelSource::cancel` 无订阅者持久化）。 |
| 2．单问与批量 AskUser 策略与校验 | `7eedb63` | `askuser` 内联单测 5 项（结构边界、批量→单问降级、`AutoSkip`、审批上下文与可恢复降级错误）。 |
| 3．受控派发注册表与重复调用守卫 | `98cba6d` | [registry_repeatguard.rs](../../../crates/arbitrate-tools/tests/registry_repeatguard.rs) 5 项（注册表有序去重、空/未知/只读拦截、取消预检、`ToolExecution` 策略绑定、`RepeatGuard` 连续阈值与流式装饰器不外泄提醒）。 |
| 4．三平台沙箱能力矩阵与 Linux Landlock trampoline | `77a21ec`、`192c890` | [sandbox_trampoline.rs](../../../crates/arbitrate-tools/tests/sandbox_trampoline.rs)（`harness = false`）与 3 项单元单测：验证选项编解码与空目录拒绝、macOS 原生 `/usr/bin/sandbox-exec --` 写/截断/环回 TCP 放行与拦截、Linux 原生 Landlock `ABI::V3` 写/截断限制与失败 `127` 退出码、Windows 能力降级透传。 |
| 5．单所有者可验证进程树清理与后台任务管理 | `f590629`、`5ab88b9`、`5d864ec` | [bgjob.rs](../../../crates/arbitrate-tools/tests/bgjob.rs) 10 项 + 4 项单元单测（含 Unix `ReapingLeader` 取消保护与 Windows `proc_windows` 故障注入单测）：覆盖环形缓冲溢出、并发上限、正则/超时/取消等待、前台 8 KiB 头 + 64 KiB 尾快照与 `capture_gap_bytes`、前台启动成功后立即 `shutdown()` 跟踪、手动作业 API（`finish`/`set_killer`/`write_output`）对托管进程作业 no-op、Unix `ReapingLeader` 提交 `waitpid` 前不可逆禁发信号、Windows Job Object + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` + 回滚移交。 |
| 6．跨平台句柄绑定 `O(1)` 防盲写文件观测存储 | `47effea` | [fsobserve.rs](../../../crates/arbitrate-tools/tests/fsobserve.rs) 4 项（新建放行、盲写拒绝、过期与省略状态、缺失修改时间时拒绝匹配、读后登记前替换检测、同长度同 mtime 的原子替换依靠文件身份检出、20 线程并发）。观测基于文件身份、长度和修改时间。 |
| 7．轻量 LSP 客户端与统一批次关闭管理器 | `5aa6977`、`5ab88b9`、`5d864ec`、`cef1c69`、`0063713`、`1f7509c`、`9e66285` | [lspclient.rs](../../../crates/arbitrate-tools/tests/lspclient.rs) 18 项（`Content-Length` 帧分片与边界保护、语言检测与 `file://` URI 编解码、冷启动失败/取消回收与立即重启、同 URI 取消/`abort()`/跨运行时释放的排干与 `ClosedBeforeSend` 重选、排干中断由 `Manager` 锁内登记关闭批次、`ReapRoundDriver` 支持活跃等待方启动未运行的回收任务、回收回调 panic 保留所有权可重试、统一批次 `Closing` 与部分失败重试、`shutdown()` 优雅退出重读复用既有回收轮次）。 |

## 实现复评加固

PR #15 多轮代码复评提交为 `5d864ec`、`cef1c69`、`0063713`、`1f7509c`、`9e66285` 与 `bbe6800`：

| 模块 | 复评修复与新增回归用例 |
| --- | --- |
| 权限策略与取消（`5d864ec`、`bbe6800`） | `approve_prepared_path()` 无条件以 `PreparedTarget::physical()` 生成审批与钩子目标，新增仅由 `reanchor()` 递增的 `cwd_generation` 并在单次 `state.read()` 持锁窗口内原子校验；`CancelSource::cancel()` 改用 `send_replace(true)` 保证无订阅者时持久化取消状态；补测 `approve_prepared_path_uses_prepared_physical_target_and_rejects_reanchor_aba` 与 `cancel_without_subscribers_persists_for_future_signals`。`bbe6800` 修正 Windows 下报错断言路径 Debug 转义匹配。 |
| 进程树与后台作业（`5d864ec`） | `proc_unix.rs` 引入 `UnixTreePhase::ReapingLeader` 并在提交 `waitpid` 前切换且保留 `reap_join`，防止取消后重试或 `Drop` 向可能复用的 PGID 再发 `SIGKILL`；限制 `Job::finish`/`set_killer`/`write_output` 仅作用于手动作业；补测 `cancel_during_reaping_leader_never_resends_sigkill_on_retry_or_drop` 与 `manual_apis_are_noop_on_managed_process_jobs`。 |
| LSP 客户端与管理器（`5d864ec`、`cef1c69`、`0063713`、`1f7509c`、`9e66285`） | 新增 `InFlightDrainGuard` 与 `DrainTaskGuard` 覆盖 `abort()` 与跨/无 Tokio 运行时析构路径，排干固定调度在客户端保存的运行时上，未完成析构时先标记连接失效并经 `Manager` 锁内登记关闭批次；回收器改为 `child_slot.as_mut()` 就地可变借用（仅成功时释放）防止 panic 丢失所有权；引入 `ReapRoundDriver` + `SpawnTicket`，既确保未启动任务在所有派发丢失时结算为 `CloseFailed`，又允许活跃运行时上的等待方唤醒并执行同一批次中尚未运行的回收任务；新增 8 项 LSP 集成回归用例。 |

## 契约同步与依赖变更

- 同步更新权威文档 [docs/plans/m2-headless-agent.md](../../plans/m2-headless-agent.md)（§B1 补齐两阶段文件句柄权限、单所有者 `bgjob`、Linux Landlock trampoline 与 `lspclient` 统一批次关闭契约；§B2 登记 Skill `PlanAnalyze` 跳过遥测；§M2.4 D1 登记 `arbitrate` 主入口 `run_trampoline_if_requested()` 交接）。
- [crates/arbitrate-tools/Cargo.toml](../../../crates/arbitrate-tools/Cargo.toml) 仅在 `[target.'cfg(unix)'.dependencies]` 新增 `libc = "0.2.191"`（工作区既有锁定版本，无新增外部 crate），[Cargo.lock](../../../Cargo.lock) 仅同步该边；冻结资产与 M2.0 既有契约文件零修改。

## 本地验收

环境为 `aarch64-apple-darwin`，Rust `1.90.0 (1159e78c4 2025-09-14)`，验证冻结实现 `bbe6800247d37d28e4123fe351d5b63223b986ba`。

| 门禁 | 结果 |
| --- | --- |
| `cargo fmt --check --all` 与 `git diff --check` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-tools --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --workspace --locked -- -q` | 925 项 libtest 测试结果通过（含 `skill_and_mgr` 6 次子进程验证）、0 失败、5 项按配置忽略；另 `sandbox_trampoline`（`harness = false`，2 项用例）通过。 |
| 依赖图默认构建与 `cargo test --locked --test dependency_graph --all-features -- -q` | 各通过 8 项。`arbitrate-core` 零网络/UI 边界与跨 crate 依赖图保持通过。 |
| `git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE assets/builtin-skills crates/arbitrate-tools/tests/contracts.rs crates/arbitrate-tools/src/callbacks.rs crates/arbitrate-tools/src/spawner.rs` | 冻结资产与 M2.0 契约零差异 |
| Windows 交叉检查 | 本机未安装 `x86_64-pc-windows-gnu` 目标，未在 macOS 本地执行交叉检查；Windows 原生构建、严格 Clippy 与全量测试已由 `windows-latest` CI runner 原生验证通过。 |

`arbitrate-tools` 定向测试包含单元测试 13 项、[contracts.rs](../../../crates/arbitrate-tools/tests/contracts.rs) 1 项、[permission.rs](../../../crates/arbitrate-tools/tests/permission.rs) 22 项、[registry_repeatguard.rs](../../../crates/arbitrate-tools/tests/registry_repeatguard.rs) 5 项、[sandbox_trampoline.rs](../../../crates/arbitrate-tools/tests/sandbox_trampoline.rs) 2 项、[bgjob.rs](../../../crates/arbitrate-tools/tests/bgjob.rs) 10 项、[fsobserve.rs](../../../crates/arbitrate-tools/tests/fsobserve.rs) 4 项及 [lspclient.rs](../../../crates/arbitrate-tools/tests/lspclient.rs) 18 项全部通过。

## 三平台原生 CI

早期迭代中，`5aa6977`→`5ab88b9`→`192c890` 解决了 Windows 专有 Clippy 告警与非 Unix 条件编译并首次三平台通过（[历史实现 CI `48073013125`](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/48073013125)）。PR 复评加固推送 `9e66285` 在 `ubuntu-latest` 与 `macos-latest` 全部通过，`windows-latest` 检出新补的权限拒绝报错断言需匹配 Rust Debug 转义路径（[历史 CI `48515962541`](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/48515962541)）；`bbe6800` 修正后三平台全绿。

冻结实现 SHA `bbe6800247d37d28e4123fe351d5b63223b986ba` 的 Push 三平台原生 CI 全部通过。[实现 CI `48517879161`](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/48517879161)

| Runner | 结果 | 证据 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`（3m12s），格式、严格 Clippy、工作区锁定测试（含原生 Linux Landlock）、`cargo-deny` 与 `x86_64-unknown-linux-musl` 检查 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/48517879161/job/149052596666) |
| `macos-latest` | `completed / success`（3m12s），格式、严格 Clippy 与工作区锁定测试（含原生 macOS Seatbelt） | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/48517879161/job/149052596158) |
| `windows-latest` | `completed / success`（5m4s），Windows 原生构建与链接、格式、严格 Clippy 和工作区锁定测试（含 `NtCreateFile`、Job Object 与故障注入、NTFS 文件观测） | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/48517879161/job/149052596686) |

## 后续联动

- **Plan 5（M2.2 下）**：24 个内置工具与 MCP 客户端直接消费本批 `PermissionPolicy`、`AskUserPolicy`、`Registry`、`RepeatGuard`、`sandbox`、`bgjob`、`FileObserveStore` 与 `lspclient`。
- **Plan 7（M2.4 D1）**：`src/main.rs` 在解析参数或初始化 Tokio runtime 前第一行调用 `arbitrate_tools::sandbox::run_trampoline_if_requested()`。
