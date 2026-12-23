# M4 Plan 1 工作树管理代码评审

- **状态**：已通过（本地代码评审与实现提交 `6743c80` 的三平台原生 CI 均通过）
- **目标计划及冻结基线**：[执行计划](../superpowers/plans/2026-12-22-m4-plan1-worktree.md)正文第 1–120 行，SHA-256 为 `be3c0efee180689a4faa91d698fecacc975df2ad2703ed01d4ec7acd6e9e43f6`（复算前将已勾选项还原为未勾选、§3 最后一列还原为“待实施”；本次代码评审未修改冻结计划正文及计划评审状态）。[阶段规划](../plans/m4-orchestration.md)与计划基线已核对。
- **实施前基线及当前代码基线**：实施前基线为 `c87638b998fe84a17598b4efb5a1cef5787fca85`；首次增量评审前内容摘要 `44b9e9f8a4cd2a6fa4b8f6c6b42f11a45a81c3f05043974428805177f9614429`，推送前复核起点为 `c65efd522ec1a61e1ea35454bbac7defb4a3650149aa0a515eb89e2c3ad3a6a1`，最终本地验收内容摘要为 `43d1c89ab87902d23ba47e3c628686019e530b08613795579353b43b71573988`（按下方命令覆盖所有已跟踪修改及新增源码/测试/契约文档，评审记录自身不计入）。
- **本次阶段**：再次增量评审。按用户指令复核 C05–C13 修改及关联的 T1–T6 取消、回滚、子模块和命令行验收证据。
- **常规预算**：完整评审 2/3，首次增量评审 2/2
- **后续阶段及本次实际轮次**：首次增量评审 2 轮（第 1 轮三路并行核查并修复 9 组缺陷与测试缺口；第 2 轮独立复核发现并修正 3 项残留问题并再次复核通过，剩余 P0/P1 为 0）。针对并发创建、保存期间取消和子模块过滤器复现并定位根因。再次增量评审 2 轮，完成定向修复与关联复核。
- **完整评审覆盖及复核**：已完成
- **任务与验收覆盖**：见[计划 §3](../superpowers/plans/2026-12-22-m4-plan1-worktree.md#3-行为覆盖记录)。本地 Seek 锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`，静态核对 `docs/prd/archive/feature-subagent.md` §3.8、`internal/worktree`、`internal/tools/{enterworktree,exitworktree}`、`internal/worktreecli`、`internal/tui/commands*.go` 与 `cmd/seek/main.go`。偏差（非 Git/无 Git 启动 GC 静默跳过以保持 `-json` 洁净 stderr；工作树工具新增三类权限审批）均与冻结计划一致；子代理接入归 Plan 2，原 M3 手测继续按 `docs/deferred.md` 跟踪。
- **重写边界**：仅用 Rust 与本地 Git，未引入 Go 源码、模块、工具链、运行时、旧数据迁移或上游测试依赖；CLI/TUI 均使用 `arbitrate`；`Cargo.toml`/`Cargo.lock`、构建脚本、CI、冻结资产与 `tests/fixtures/cli-subcommands.json` 均无违规变更。

```sh
{ git diff --name-only c87638b -- crates src tests docs/plans docs/DECISIONS.md docs/m2-state-schema.md; git ls-files --others --exclude-standard -- crates src tests; } | LC_ALL=C sort -u | xargs shasum -a 256 | shasum -a 256
```

## 已解决 P0/P1

| 编号 | 位置和修正 | 验证 |
| --- | --- | --- |
| M4-1-C01 | `worktree/cleanup.rs` 限定未跟踪文件清理范围，恢复索引和文件时不移动分支。救援引用在丢弃期间受锁和 Git 事务保护 | 文件晚到、跨状态目录回收、同秒救援、真实 stash 恢复 |
| M4-1-C02 | `worktree/mod.rs`、`gc.rs` 跳过符号救援引用，区分显式退出收尾与孤儿删除，按预期 OID 复核占用 | 有效引用仍可回收，未合并提交及并发检出保留，事务取消释放锁 |
| M4-1-C03 | `worktree/cleanup.rs`、`gc.rs` 在阻塞线程读写归属记录，显式退出复用活动租约。无 Git 时启动静默跳过 | 状态和工具测试、跨进程互斥、无盘快照与 NDJSON |
| M4-1-C04 | 修正纳秒用例的数量级和 macOS 路径别名断言。仅在 macOS 测试准备阶段预启动临时编译的 gh 替身 | 根库 84 项通过、2 项按原配置忽略。真实 5 秒探测超时和参数校验未变 |
| M4-1-C05 | `worktree/mod.rs`（`reference`/`refs`/`parse_ref_line`）、`gc.rs`、`tests/cli_worktree.rs`：精确匹配单引用名避免子前缀误伤；`refs/arbitrate/worktrees/` 符号引用单条警告跳过而不中止整轮孤儿 GC；`prune_discarded` 重验遇并发符号引用单条跳过；`cli_worktree` 改用跨平台 Rust 替身触发孤儿阶段枚举失败 | `symbolic_worktree_pin_is_skipped_without_aborting_orphan_gc`、`cli_worktree` 7/7 通过 |
| M4-1-C06 | `worktree/mod.rs`（`create_inner`/`rollback_created`）、`worktree/scenarios.rs`：不再吞掉 `create_ref` 期间的取消信号；显式追踪 `added`/`pinned`，对 `worktree add` 后取消、permit 失效或归属保存失败安全回滚本次创建的工作树、分支（经 `RefTransaction` 复核未检出后条件删除）与已创建的 pin，绝不误删并发竞态分支或既有冲突 pin | `worktree_create_cancel_during_pin_rolls_back_checkout_and_branch`、`worktree_create_conflict_rollback_preserves_racing_branch` 通过 |
| M4-1-C07 | `worktree/cleanup.rs`（`status`）：移除多余的 `--ignore-submodules=dirty`，对齐 T3 与上游 `worktree.go:250`，使脏子模块正确计入变更并在 `keep` 时保留 | `dirty_submodule_is_reported_by_status_and_kept_by_cleanup` 通过 |
| M4-1-C08 | `worktree/gc.rs`（`remove_stale`）：扫描 `<common>/worktrees/` 时跳过无关损坏/不可读的兄弟条目，保留对匹配条目的严格核验与歧义拒绝 | `stale_metadata_cleanup_ignores_corrupt_unrelated_sibling_admin_dir` 通过 |
| M4-1-C09 | `worktree/mod.rs`（`reserved`/`reserved_branch`）、`worktree/cleanup.rs`（`validate_record`）：拒绝 `"arbitrate"`、`"arbitrate/wt"`、`"seek"`、`"seek/wt"`、`"HEAD"` 作为分支名（避免 D/F 冲突毒化自动分支），同时保持 `"HEAD"` 作为 `base` 可用 | `reserved_branch_prefixes_and_head_are_rejected_while_head_base_works` 通过 |
| M4-1-C10 | `crates/arbitrate-tools/src/permission.rs`（`Action::to_approval_request`）：拆分 `Kind::ExitWorktree`（默认 `"keep"`）与 `Kind::DiscardWorktree`（默认 `"discard"`），避免 `command: None` 时把显式丢弃误标为 `keep` | `discard_action_approval_summary_defaults_to_discard_without_command` 通过 |
| M4-1-C11 | `crates/arbitrate-tools/src/tools/worktree.rs`（`ExitWorktree::execute`）：将 `args.path.is_empty()` 改为 `args.path.trim().is_empty()`，使纯空白 `path` 在步骤 ② 报 `ToolError::InvalidArgs`，不进入授权弹窗或会话授权 | `exit_worktree_rejects_whitespace_only_path_before_authorization` 通过 |
| M4-1-C12 | `tests/cli_tui.rs`：强化 `/worktrees` 非 Git 报错断言（拒绝 `unavailable` 假通过并校验 `/worktrees: git worktree:` + `not a git repository`），补齐真实 Git 仓库 `/worktrees` 表格渲染端到端用例 | `cli_tui` 11/11 通过 |
| M4-1-C13 | 补齐 T1/T4/T6 关键覆盖：`git.rs` 外部过滤器拒绝与 `GIT_*` 环境清洗；`scenarios.rs` `orphan_after<=0` 零 Git 调用、截断边界与负数 `older_than`、第一步失败仍执行第二步；`tests/worktree.rs` 同仓双项目孤儿 GC 隔离；`session_runtime.rs` 会话切换保留活动表与跨仓库/日期 schema 字节一致；`cli_json_ndjson.rs` 校验 `projects/<pid>/` 仅含 `worktrees`；`cli_session_nosave.rs` 补齐过期干净孤儿+脏树诱饵矩阵（含 Windows `canonical_project_root` 对齐及 stderr/NDJSON 校验）与真实 CLI 二进制 `SIGINT` 取消触发 `runtime.shutdown()` 释放会话锁验证 | 新增/强化全部用例通过，全量测试增至 1,739 项通过 |
| M4-1-C14 | `worktree/mod.rs` 仅对明确成功的 add 执行回滚。即使路径、分支、OID 完全相同，也保留并发创建者的工作树。持租约保存后重验取消与授权，回滚前检查登记、HEAD 和索引，成功后清除已写入的记录。无法确认创建归属时保留现场并提示检查 | `worktree_create_failed_add_preserves_racing_checkout` 和 `worktree_create_cancel_during_save_never_publishes` 修复前均失败，修复后创建场景 4/4 通过 |
| M4-1-C15 | `worktree/{cleanup,git}.rs` 在递归 status 前核验已初始化子模块的路径、元数据和过滤器配置，避免触发外部过滤器 | 直接与嵌套子模块的过滤器拦截、普通脏子模块计数和 keep 均通过 |
| M4-1-C16 | `cli_worktree` 注入指向其他仓库的 `GIT_DIR`，`cli_session_nosave` 以已授权的 `session_end` hook 标记验证 SIGINT 触发会话关闭 | CLI 两组 18/18 通过，覆盖真实环境隔离及优雅关闭 |
| M4-1-C17 | 首轮 CI `51221157656` 的 Windows 测试停在 `worktree_create_cancel_during_save_never_publishes`。移除单阻塞线程限制与等待通道，改用仅测试构建启用的保存后回调，确认记录落盘，再注入取消并断言回滚 | 本地工作树单测 22/22。首次运行的 Linux 通过，macOS 未分配到运行器，Windows 手动停止。最终原生结果按修复提交重新验证 |

- **未解决 P0/P1**：无
- **延后 P2**：无新增
- **本次未完成改动与清理情况**：无未完成改动；临时测试辅助软链 `/tmp/fastgit` 已清理。

## 验证结果

在 macOS arm64、Rust 1.90.0 上对最终验收基线 `43d1c89ab87902d23ba47e3c628686019e530b08613795579353b43b71573988` 实测通过。此次 Cargo 测试与 Clippy 均使用 `--target-dir target/m4-plan1`。

| 检查 | 命令与范围 | 结果 |
| --- | --- | --- |
| 格式与 diff 空白检查 | `cargo fmt --check --all`、`git diff --check` | 通过（退出 0） |
| 静态检查 | `cargo clippy --workspace --locked -- -D warnings` | 通过（退出 0，0 告警） |
| 依赖图门禁 | `cargo test --locked --test dependency_graph -- -q`、`cargo test --locked --all-features --test dependency_graph -- -q` | 通过（默认与全特性各 9/9 通过） |
| 定向测试 | `arbitrate-tools` worktree 库测试（22/22）、`worktree`（15/15）、`worktree_tools`（6/6）、`permission`（22/22）、`session_runtime`（28/28）、`cli_worktree`（7/7）、`cli_session_nosave`（11/11）、`cli_json_ndjson`（11/11）、`cli_tui`（11/11）等全部 T9 目标 | 通过（0 失败） |
| 全工作区门禁 | `cargo test --workspace --locked -- -q` | 通过（退出 0；按无过滤测试汇总行统计 **1,742 passed; 0 failed; 8 ignored**，macOS 原生沙箱检查通过） |

- **本地代码评审结论**：**通过**（无未解决 P0/P1）。
- **集成与签收**：实现提交的原生 CI 结果见[交付归档](../archive/m4-plan1-worktree/README.md)。PR 检查和评审通过后方可合并，签收状态以[迁移表](../MIGRATION.md#33-m4)为准。
