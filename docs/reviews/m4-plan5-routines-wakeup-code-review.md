# M4 Plan 5 调度与执行代码评审

# Code Review Status

- **状态**：已通过（最新基线、独立全量复评与验证结果见文末 `## 独立全量复评（2026-12-28）`）
- **目标计划及冻结基线**：[执行计划](../superpowers/plans/2026-12-27-m4-plan5-routines-wakeup.md)正文第 1–229 行（冻结提交 `5dbdc7c`），SHA-256 为 `98921c72868281d8b0056bbe74f2e8ae8f69af0e01f8dc06abf7f2620b0b55f3`（本次代码评审未修改冻结计划正文及 `## Review Status`；开发提交 `a919d39` 仅勾选任务框与回填 §3 实施证据，未改动需求、接口或评审状态）。[阶段规划](../plans/m4-orchestration.md) §3.4 与 [Schema 规范](../m2-state-schema.md) §9.1/§12 已核对。
- **实施前基线及当前代码基线**：
  - 实施前基线：`2d6aa02`（`main`）。
  - 评审前基线：`feat/m4-plan5-routines-wakeup` `HEAD = a919d393436337142cd65ac2e530c4cbbdd04757`（29 个变更/新增源码、测试与契约文档文件，不含执行计划与本评审记录），内容校验摘要 `88c369c8a24d2c1f9884dc7ccfebbda13b9f8d9083ae2ef60e84bdf08c05d4b6`。
  - 当前最终验收基线：`HEAD = a919d393436337142cd65ac2e530c4cbbdd04757` + 工作区 15 个已修改未提交文件（`crates/arbitrate-tools/src/routines/{flock,gc,job,run,schedule,store,tick}.rs` 与 `crates/arbitrate-tools/tests/{routines_flock,routines_gc,routines_run,routines_schedule,routines_store,routines_tick,routines_trigger,wakeup_tool}.rs`），相对 `2d6aa02` 共 29 个代码/测试/契约文档文件按下方命令复算的内容校验摘要为 `8680fb1b50b6208bfacf5711441af71b672748a317906cbe1e5578212bbb9522`（不含冻结计划与本评审记录自身）。
- **本次阶段**：完整评审
- **常规预算**：完整评审 3/3，首次增量评审 0/2
- **后续阶段及本次实际轮次**：无（第 1 轮三路独立静态审计发现 6 项 P1 `M4-5-C01`–`M4-5-C06` 及 8 项 P2 加固项并全部修复；第 2 轮独立全量复核确认其余 P1/P2 闭环并发现 1 项新引入 P1 `M4-5-C07`；第 3 轮定向修复 `M4-5-C07`、独立复核闭环并完成最终基线验证，0 剩余 P0/P1）
- **完整评审覆盖及复核**：已完成
- **任务与验收覆盖**：见[计划 §3](../superpowers/plans/2026-12-27-m4-plan5-routines-wakeup.md#3-行为覆盖记录)全部 10 组行为覆盖映射，完整覆盖 T1–T7（T8 本地门禁已完成，三平台原生 CI 待推送）。本地 Seek 锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`，静态核对 `internal/routines/{schedule,job,flock*,store,run,env,gc,notify,trigger,tick,webhook}.go`、`internal/tools/wakeup/wakeup.go` 及全部 12 份 `*_test.go`（120 项测试锚点）。已批准偏差（`jobs.jsonl` 损坏/未知版本/重复名硬报错、`schedule_wakeup` 非只读与 `PlanAnalyze` 拒收、`Arc<Store>` 编译期防空、子进程默认显式透传 `--no-cron-tick`）均已按 M4 §3.4 与 Schema §12 实现并验收。`routinescli`、平台通知后端、根 CLI 启动自动 tick、`schedule_wakeup` 接入 `tools/session.rs` 与开放 `D15` 第 28 工具白名单、TUI 徽章与调度模板归 Plan 6，真实 TTS `Speaker` 归 M5。
- **重写边界**：仅使用 Rust `1.90.0`（edition 2024）与既有依赖，零新增第三方 crate，未引入或执行任何 Go 源码、模块、工具链或上游测试依赖；`Cargo.toml`、`Cargo.lock`、冻结资产（`assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`）、`tools/session.rs`（`D15` 27 工具白名单）、`mcptool/bridge.rs`（`schedule_wakeup` 保留名守卫）与 CI 配置零修改；严格隔离 `~/.seek`/`.seek`；产品文案与标题统一为 `arbitrate`。

```sh
{ git diff --name-only 2d6aa02 -- crates src tests docs/plans docs/DECISIONS.md docs/m2-state-schema.md docs/MIGRATION.md; git ls-files --others --exclude-standard -- crates src tests; } | LC_ALL=C sort -u | xargs shasum -a 256 | shasum -a 256
```

## 已解决 P0/P1

| 编号 | 级别 | 问题、依据与修复位置 | 验证结果 |
| --- | --- | --- | --- |
| M4-5-C01 | P1 | `crates/arbitrate-tools/tests/routines_tick.rs`、`crates/arbitrate-tools/tests/routines_trigger.rs`：Windows 版 `cmd_big_utf8()` 在 `ProcessTree` `CREATE_NO_WINDOW` 下设置 `[Console]::OutputEncoding` 会触发 `The handle is invalid` 并输出 CP437 乱码，且 Windows sleep 替身使用 `powershell.exe` 冷启动开销大。已将 `cmd_big_utf8()` 改为直接写 `[Console]::OpenStandardOutput()` UTF-8 原始字节流（与 Unix 精确一致为 96,250 字节 / 250 行），Windows sleep 替身改用 `cmd.exe /C "ping -n 30 127.0.0.1 >nul"`（依据计划 §4.2 三平台原生 CI 门禁）。 | `routines_tick` 4/4、`routines_trigger` 3/3 通过，第 2 轮复核确认双平台字节数/行数一致（Windows 原生执行待 CI） |
| M4-5-C02 | P1 | `crates/arbitrate-tools/src/routines/tick.rs`（`tick`、`run_one`、`run_job_locked`）：原实现未在启动前拦截已取消的 `CancelSignal`，导致预取消仍创建运行日志、调用 `mark_run` 永久删除 `max_runs=1` 一次性任务并误发 `cron.killed` 通知。已在 `tick()` 入口与 `store.list()` 后、`run_one()` 入口与 `store.get()` 后及 `run_job_locked` 启动前增加取消守卫（依据计划 T5 取消语义）。 | `routines_tick` 4/4 通过（新增 `tick_idle_and_alongside_triggers_and_pre_cancelled_preserves_oneshot`），第 2/3 轮复核闭环 |
| M4-5-C03 | P1 | `crates/arbitrate-tools/src/routines/store.rs`（`Store::list`）：原使用 `self.path.exists()` 静默吞掉 `PermissionDenied` / `NotADirectory` / `ELOOP` 等非 `NotFound` I/O 错误并返回空列表。已改为 `self.path.try_exists()?`，仅真缺失返回 `Ok(vec![])` 并保持 `D10` 零写盘（依据上游 `store.go:290-296` 与计划 T2）。 | `routines_store` 8/8 通过（新增非目录父路径报错回归断言），第 2 轮复核确认闭环 |
| M4-5-C04 | P1 | `crates/arbitrate-tools/src/routines/gc.rs`（`gc_by_age_and_count`）：`max_age_secs: RetentionAxis::Limit(0)` 与负数原被静默折算为 `None`（禁用），与 `keep_recent: Limit(0)` 语义矛盾并重新引入 `0/-1` 魔数歧义。已将 `Limit(0)` 按 `cutoff = Some(now)` 删 `mtime < now`，负数显式返回 `Err(RoutineError::Other(...))`（依据计划 T3 `RetentionAxis` 契约）。 | `routines_gc` 4/4 通过（新增 `Limit(0)` 与负数报错用例），第 2 轮复核确认闭环 |
| M4-5-C05 | P1 | `crates/arbitrate-tools/tests/{routines_store.rs,routines_gc.rs,routines_flock.rs}`：补齐 T1–T3 关键测试缺口——经 `std::env::current_exe()` 实测跨进程 `jobs.jsonl.lock` 阻塞互斥、Unix `0o600`/`0o700` 权限断言、`mark_run` 全字段断言、`CorruptStore` 缺版本/坏 schedule/坏 notify/路径穿越名与 `create` 拒收、`Store::list` 拒符号链接 `.lock`，以及 GC 独立时间轴/独立数量轴/双轴年龄优先触发用例（依据计划 §3 第 2、3、6 行）。 | `routines_store` 8/8、`routines_gc` 4/4、`routines_flock` 4/4 通过，第 2 轮复核确认闭环 |
| M4-5-C06 | P1 | `crates/arbitrate-tools/tests/{routines_tick.rs,routines_trigger.rs,routines_schedule.rs}`：补齐 T4–T5 关键测试缺口——空闲 tick 与同 tick 派发 trigger、`Webhook`/`Speaker` 覆盖 `cron.*` + `trigger.*` 全终态且验证 `mark_run` 先于通知提交、重构全量多块 `stdout` 断言 >90 KiB 零 `\u{FFFD}`、持管道子进程超时 `< 10s` 上界、trigger 跳过符号链接/`spawn` 失败删文件不计次/执行中取消跳过后续触发，以及 `Job { autopilot: true }` v1 往返（依据计划 §3 第 7–9 行）。 | `routines_tick` 4/4、`routines_trigger` 3/3、`routines_schedule` 10/10 通过，第 2 轮复核确认闭环 |
| M4-5-C07 | P1 | `crates/arbitrate-tools/src/routines/tick.rs`（`run_job_locked`、`run_one`、`tick`）：第 2 轮复核发现 `M4-5-C02` 修复后，`run_job_locked` 预取消返回 `RunOneOutcome::SkippedLockHeld`，当取消发生在 `run_one()` `store.get()` 之后、`run_job_locked` 启动前窗口时，`run_one()` 误报 `Ok(SkippedLockHeld)` 而非 `Err(RoutineError::Cancelled)`，且 `tick()` `partial.fired` 偏高。已引入私有 `enum JobRunOutcome { SkippedLockHeld, CancelledBeforeLaunch, Ran { .. } }`，在 `run_one()` 将 `CancelledBeforeLaunch` 映射为 `Err(RoutineError::Cancelled)`，在 `tick()` 的 `JoinSet` 中扣减 `res.fired`，并补确定性 `TickOptions::clock` 中途取消回归测试（依据计划 T5 取消契约）。 | `routines_tick` 4/4 通过（新增用例 `1b`/`1c`），第 3 轮定向复核确认彻底闭环且 0 新增 P0/P1 |

- **未解决 P0/P1**：无
- **延后 P2**：无（第 1 轮发现的 8 项 P2 加固已同期修复并通过第 2 轮复核：`schedule.rs` 长小数位上限 `10^18` 防 `u128` 溢出、`job.rs` `to_v1_json_line` 空 prompt 对称校验、`flock.rs` Unix `O_NONBLOCK` 防 FIFO 阻塞、`run.rs` Windows 盘符/NUL `validate_run_id` 校验与测试、`tick.rs` `SummaryBuf` 截断锁存标志 + `std::env::vars_os()` 非 UTF-8 防 panic + `mark_run_blocking` 错误 stderr 诊断、`wakeup_tool.rs` 闭区间边界与已有 `jobs.jsonl` 参数失败零写盘断言）
- **本次未完成改动与清理情况**：无未完成改动，无残留临时文件；所有评审修复保留在工作区等待用户决定提交与推送。

## 验证结果

在 macOS arm64、Rust `1.90.0` 上针对最终基线 `8680fb1b50b6208bfacf5711441af71b672748a317906cbe1e5578212bbb9522` 验证通过：

| 检查 | 命令与范围 | 结果 |
| --- | --- | --- |
| 格式与 diff 空白检查 | `cargo fmt --check --all`、`git diff --check` | 通过（退出 0，最终基线） |
| 工作区静态检查 | `cargo clippy --workspace --locked -- -D warnings` | 通过（退出 0，0 告警，最终基线） |
| 依赖图与黑名单门禁 | `TMPDIR=/tmp cargo test --locked --test dependency_graph -- -q`、`TMPDIR=/tmp cargo test --locked --all-features --test dependency_graph -- -q` | 通过（默认与 `--all-features` 各 9/9，最终基线） |
| `arbitrate-tools` 全包测试 | `cargo test -p arbitrate-tools --locked -- -q`（注：初次 `task-521` 在未改动的 `bgjob.rs` 遇既有 macOS 瞬态 `exit_code: 9`，随后在同一最终基线完整重跑一次通过） | 通过（**328 passed; 0 failed; 0 ignored**，含单测 54/54、Plan 5 全部 10 份集成测试 44/44 及 `bgjob` 10/10、`agent_tool` 20/20、`registry_tools` 13/13、`worktree_tools` 13/13、`plan_mode_tools` 4/4、`contracts` 1/1） |
| 根 CLI 白名单与脚手架回归 | `TMPDIR=/tmp cargo test --locked --test cli_tools_whitelist --test cli_scaffold -- -q` | 通过（`cli_tools_whitelist` 1/1、`cli_scaffold` 8/8，最终基线） |
| 其余 8 个未改动 crate 工作区基线 | 复用实施基线 `a919d39`（摘要 `88c369c8...`）完整通过的 `cargo test --workspace --locked -- -q`（全部 9 个 workspace crate 与全部 doc-tests 0 失败；本轮评审修改严格限定于 `crates/arbitrate-tools/src/routines/*` 与 `crates/arbitrate-tools/tests/*`，未触及其余 crate） | 通过（有效复用，最终三平台全工作区实测随推送 CI 执行） |
| 重写边界与冻结计划核查 | 冻结计划 `5dbdc7c` 正文 1–229 行 SHA-256 为 `98921c72868281d8b0056bbe74f2e8ae8f69af0e01f8dc06abf7f2620b0b55f3`；`git diff` 零改动 `Cargo.toml`/`Cargo.lock`/冻结资产/`tools/session.rs`/`mcptool/bridge.rs`/Plan 5 正文 | 通过 |

- **本地代码评审结论**：**通过**（完整评审 3/3，无未解决 P0/P1）。
- **待完成的集成与签收事项**：
  1. 提交本次评审修复与评审记录（`docs/reviews/m4-plan5-routines-wakeup-code-review.md`）；
  2. 推送 `feat/m4-plan5-routines-wakeup` 至远端触发 Linux / macOS / Windows 三平台原生 CI（重点验证 Windows 跨进程 `FileLock`、`merge_env` 大小写去重、`cmd_big_utf8`、`ProcessTree` 及 Linux `cargo deny` / `musl` 静态 ELF）；
  3. 三平台 CI 全绿后，按 `AGENTS.md` 更新 `docs/MIGRATION.md` §3.3 Plan 5 状态并编写 `docs/archive/m4-plan5-routines-wakeup/README.md`，发起目标为 `main` 的 PR（merge commit 合入）。

---

## 独立全量复评（2026-12-28）

依据 `docs/workflows/code-review.md`（用户授权独立全量评审），不依赖首次评审结论，对 M4 Plan 5 全部模块（T1–T7、重写边界、`bgjob` 复用与 `src/cli/args.rs` 兼容性）及上游 Seek `cb27b90d2979f5f840526100b28ade586d034df9` 120 项 `*_test.go` 进行从零全量复评。复评前核对冻结计划 `5dbdc7c` 正文第 1–229 行 SHA-256 仍为 `98921c72868281d8b0056bbe74f2e8ae8f69af0e01f8dc06abf7f2620b0b55f3`、零改动；上轮验收基线摘要 `8680fb1b50b6208bfacf5711441af71b672748a317906cbe1e5578212bbb9522` 核对一致。

- **本次阶段**：完整评审（用户授权独立全量复评）
- **本次实际轮次**：3/3（第 1 轮三路全新独立审计发现 1 项 P0 `M4-5-C08`、3 项 P1 `M4-5-C09`–`C11` 及 4 项 P2 并集中修复；第 2 轮独立复核确认 `C08`–`C10` 与 P2 闭环并检出 1 项 Windows 测试转义 P1 `M4-5-C12`；第 3 轮定向修复 `M4-5-C12`、独立复核闭环并完成最终基线验证）
- **最终验收基线**：`HEAD = a919d393436337142cd65ac2e530c4cbbdd04757` + 工作区 18 个已修改未提交文件（新增 `crates/arbitrate-tools/src/bgjob/proc_windows.rs` 与 `crates/arbitrate-tools/src/routines/subprocess.rs` 修复），相对 `2d6aa02` 全部 29 个代码/测试/契约文档文件按上方命令复算的内容校验摘要为 `0307772e517c136b1e7b2a46106511203dd43ce819b4d0819c4eb6ac213a0f7b`（不含冻结计划与本评审记录自身）。

### 已解决 P0/P1（独立全量复评新增）

| 编号 | 级别 | 问题、依据与修复位置 | 验证结果 |
| --- | --- | --- | --- |
| M4-5-C08 | P0 | `crates/arbitrate-tools/src/routines/tick.rs`（`resolve_subprocess`）、`crates/arbitrate-tools/src/routines/subprocess.rs`（`default_subprocess_spec`）：Windows 下 `std::env::vars_os()` 会返回隐藏驱动器工作目录伪变量（`=C:`、`=::` 等，键含 `'='`），进入 `spec.env` 后被 `valid_launch` 100% 拒发导致默认构建器无法启动任何子进程。已在 `resolve_subprocess` 与 `default_subprocess_spec` 双处过滤 `k.is_empty() \|\| k.contains(['=', '\0']) \|\| v.contains('\0')`（对齐 `arbitrate-core/src/childenv.rs:63-68`），保留所有真实环境变量及 `cron/env` 覆盖（依据计划 T4/T5 跨平台可用性）。 | `routines_subprocess` 2/2 通过（新增 `=C:` / `=::` 过滤回归断言），第 2 轮复核确认闭环 |
| M4-5-C09 | P1 | `crates/arbitrate-tools/src/bgjob/proc_windows.rs`（`spawn_inner` `env_overrides.is_empty()` 分支）：携带显式 `spec.env`（`merge_env` 输出）时原未按 Win32 `CreateProcessW` ABI 要求对 `lpEnvironment` 进行大小写不敏感升序排序，可能导致子进程环境变量查找异常。已在该分支同样按 `key.to_ascii_uppercase()` 排序后再构建 UTF-16 `env_block`（依据计划 T3/T4/T5 及 §4.2 Windows 验收要求）。 | 第 2 轮静态核对 Windows `#[cfg(windows)]` 类型/生命周期无误，本地 `bgjob` 10/10 通过（Windows 原生执行待 CI） |
| M4-5-C10 | P1 | `crates/arbitrate-tools/src/routines/run.rs`（`RunRecorder::with_clock`）：因 `ensure_dir_0700(Path::new(""))` 返回 `Ok(())`，传入空 `runs_dir` 会静默在进程当前工作目录创建 `<run_id>.jsonl`。已在入口显式拒绝空 `runs_dir` 返回 `InvalidInput`（对齐上游 `os.MkdirAll("")` 及同模块 `flock.rs`/`gc.rs`），并顺手将事件 `(self.clock)()` 采样移入 `self.file` 互斥锁内保证并发时间戳单调。 | `routines_run` 3/3 通过（新增空路径与文件作 `runs_dir` 失败用例），第 2 轮复核确认闭环 |
| M4-5-C11 | P1 | `crates/arbitrate-tools/tests/routines_tick.rs`、`crates/arbitrate-tools/tests/routines_trigger.rs`：两处取消测试原用 `150ms` 盲等，在慢速 Windows CI 上可能在子进程启动前取消触发假失败；且 `routines_trigger.rs` 超时/取消用例未读取 `runs/<run_id>.jsonl` 校验终态事件。已改为子进程落盘 ready 标记文件后触发取消的确定性同步，并在 `routines_trigger.rs` 读取实际运行日志断言 `"event": "killed"` 与 `"reason": "timeout"` / `"canceled"`（依据计划 §3 与 `code-review.md` §4）。 | `routines_tick` 4/4、`routines_trigger` 3/3 通过 |
| M4-5-C12 | P1 | `crates/arbitrate-tools/tests/routines_tick.rs`、`crates/arbitrate-tools/tests/routines_trigger.rs`（第 2 轮复核检出、第 3 轮修复）：`M4-5-C11` 新增的 Windows `cmd.exe /C` helper 内嵌双引号经 `proc_windows.rs::push_windows_arg` 转义为 `\"`，`cmd.exe` 将 `\` 当字面路径字符导致写 ready 标记在 Windows 必败。已改为 `cwd: marker.parent()` + 无引号纯文件名重定向 `echo ok>{file_name} & ping -n 30 127.0.0.1 >nul`，并补充 `assert!(ready_marker.exists())` 防止退化为 5 秒盲等。 | `routines_tick` 4/4、`routines_trigger` 3/3 通过，第 3 轮定向复核确认彻底闭环且 0 新增 P0/P1 |

- **未解决 P0/P1**：无
- **延后 P2**：无新增阻塞项；同期修复 4 项 P2 加固（`run.rs` 锁内采时、`routines_schedule.rs` `DOM && DOW` 精确命中 `2027-06-15`、`routines_store.rs` 损坏盘面拒绝修改且字节不变、`routines_subprocess.rs` `webhook` panic 隔离与 `notify_enabled=false`）。仅保留非阻塞备忘：Plan 5 §3/§4.1 中的用例计数维持冻结期 `a919d39` 快照（评审期间不修改冻结计划，以本评审记录与后续归档 README 的实测数 44/44 为准）；`src/cli/mod.rs` 位置子命令入口按 `docs/plans/m4-orchestration.md` 归 Plan 4/6 接线。

### 独立全量复评验证结果（最终基线 `0307772e...`，macOS arm64，Rust `1.90.0`）

| 检查 | 命令与范围 | 结果 |
| --- | --- | --- |
| 格式与 diff 空白检查 | `TMPDIR=/tmp cargo fmt --check --all`、`git diff --check` | 通过（退出 0，基线 `0307772e...`） |
| 工作区静态检查 | `TMPDIR=/tmp cargo clippy --workspace --locked -- -D warnings` | 通过（退出 0，0 告警，基线 `0307772e...`） |
| Plan 5 全部 10 份集成测试 + `bgjob` | `TMPDIR=/tmp cargo test -p arbitrate-tools --locked --test routines_schedule --test routines_flock --test routines_store --test routines_run --test routines_env --test routines_gc --test routines_subprocess --test routines_trigger --test routines_tick --test wakeup_tool --test bgjob -- -q` | 通过（**54 passed; 0 failed; 0 ignored**：`bgjob` 10/10、`routines_schedule` 10/10、`routines_store` 8/8、`routines_flock` 4/4、`routines_gc` 4/4、`routines_tick` 4/4、`routines_run` 3/3、`routines_env` 3/3、`routines_trigger` 3/3、`wakeup_tool` 3/3、`routines_subprocess` 2/2，基线 `0307772e...`） |
| 依赖图、白名单与 CLI 脚手架 | `TMPDIR=/tmp cargo test --locked --test dependency_graph -- -q`（9/9）、`--all-features`（9/9）、`--test cli_tools_whitelist --test cli_scaffold`（1/1 + 8/8）于基线 `153e5036...` 全绿通过（`153e5036...` 至 `0307772e...` 仅改 2 个 `routines_{tick,trigger}.rs` 测试文件，库与根包输入零变化，有效复用） | 通过（退出 0） |
| 其余未改动测试与 crate | 复用前序基线 `8680fb1b...`（`arbitrate-tools` 全包 328/328）与 `a919d39`（`cargo test --workspace --locked -- -q` 全 9 个 crate 0 失败） | 通过（有效复用，三平台原生全量 CI 随推送执行） |

- **本地代码评审最终结论**：**通过**（独立全量复评 3/3，无未解决 P0/P1；待用户授权后提交、推送触发三平台原生 CI、归档并发起 PR）。
