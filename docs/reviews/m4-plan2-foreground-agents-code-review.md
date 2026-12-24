# M4 Plan 2 代理定义与前台运行代码评审

- **状态**：已通过（本地代码评审通过；实现提交 `cf93b0e` 三平台原生 CI Run `51551462032` 全部通过）
- **目标计划及冻结基线**：[执行计划](../superpowers/plans/2026-12-23-m4-plan2-foreground-agents.md)正文第 1–113 行，SHA-256 为 `bdebd3a0db1aa9f6856cb1c22e1f5f6a27efed466561b737c6489a6a543f8499`（复算时将已勾选项还原为未勾选、§3 最后一列还原为“待实施”；本次代码评审未修改冻结计划正文及计划评审状态）。[阶段规划](../plans/m4-orchestration.md)与计划基线已核对。
- **实施前基线及当前代码基线**：实施前基线为 `68bd140f14c67627facf3401d2f668cffc16bd82`；初次完整评审前内容摘要为 `30ada44fb260b6613d89902d219c50d0d0c2dc8ea4361b42484439b6a7ddb042`（修复 C01–C02 后为 `601fe22dc2baf05aba0690de21cd3f5ffbecc0f5b9679fa41d8eaf3ca5ef0ec4`）；本次独立全量复评后最终本地验收内容摘要为 `f574ca38e00e92f63171178743b2ff7a68e2d2507c8620a3368ba9521744ad17`（按下方命令覆盖所有已跟踪修改及新增源码、测试与契约文档，评审记录自身不计入）。
- **本次阶段**：完整评审（独立全量复评）
- **常规预算**：完整评审 3/3，首次增量评审 0/2
- **后续阶段及本次实际轮次**：无（初次完整评审 2 轮修复并验证 C01–C02；本次独立全量复评三路并行静态审查发现 3 项 P1 缺陷 C03–C05，第 2 轮独立复核确认 C04/C05 及 C03 主体闭合、指出 `reset_for_new` 等待时机残余，修正后第 3 轮独立复核确认 0 剩余 P0/P1 并完成受影响套件与门禁复验）
- **完整评审覆盖及复核**：已完成
- **任务与验收覆盖**：见[计划 §3](../superpowers/plans/2026-12-23-m4-plan2-foreground-agents.md#3-行为覆盖记录)全部 12 组行为覆盖映射。本地 Seek 锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`，静态核对 `internal/{agenttypes,agentsmgr,agentscli}`、`internal/subagent/{types,templates,custom,routing,manager,index,list,transcript,wireformat}.go`、`internal/tools/agent/*`、`cmd/seek/main.go` 及同包 `*_test.go`。后台任务、续作、`/agents` 与徽章归 Plan 3，无人值守归 Plan 4，调度归 Plan 5–6，原 M3 手测继续按 `docs/deferred.md` 跟踪。
- **重写边界**：仅使用 Rust 与既有依赖，未引入 Go 源码、模块、工具链、运行时或上游测试依赖；`Cargo.toml`/`Cargo.lock`、构建脚本、CI、冻结资产与 `tests/fixtures/cli-subcommands.json` 均无违规变更；命令与提示统一为 `arbitrate`，严格隔离 `~/.seek`/`.seek`（仅测试诱饵）。

```sh
{ git diff --name-only 68bd140 -- crates src tests docs/plans docs/DECISIONS.md docs/m2-state-schema.md docs/MIGRATION.md; git ls-files --others --exclude-standard -- crates src tests; } | LC_ALL=C sort -u | xargs shasum -a 256 | shasum -a 256
```

## 已解决 P0/P1

| 编号 | 位置和修正 | 验证 |
| --- | --- | --- |
| M4-2-C01 | `crates/arbitrate-tools/src/tools/worktree.rs`（`ExitWorktree::execute`）、`crates/arbitrate-tools/tests/worktree_tools.rs`：子代理调用 `exit_worktree` 时，先校验绝对路径、无 `..` 且去除尾分隔符后的叶子节点为真实目录（拒绝任何叶子符号链接，含带尾斜杠变体），再规范化并从 `OwnedWorktrees` 锁定唯一的规范路径 `target`，将其一致用于 `Action.path`、`manager.cleanup_authorized(&target, ...)` 与 `owned.remove(&target)`，消除授权前后的 TOCTOU 替换绕过与祖先别名清理后 `OwnedWorktrees` 残留 | `worktree_tools` 13/13 通过（新增叶子符号链接含尾斜杠零弹窗拒审、`Action.path` 规范化锁定与祖先别名退出后移出 `OwnedWorktrees` 回归断言） |
| M4-2-C02 | `crates/arbitrate-agent/tests/support/tools.rs`（`Dir::new`）、`crates/arbitrate-agent/src/subagent/mod.rs`（`TestDir::new`）：将 `path.canonicalize().unwrap()` 改为 `arbitrate_core::paths::canonical_project_root(&path).unwrap()`，消除 Windows 原生 CI 上 `\\?\C:\...` 前缀与 `SessionBuilder`/`worktree::Manager` 规范路径导致的 `project_id` 哈希漂移及 `git` `current_dir` 风险 | `subagent::tests` 9/9、`arbitrate-agent` 全包通过；Windows 原生复验留待 CI |
| M4-2-C03 | `crates/arbitrate-agent/src/session.rs`（`apply_compact_summary`、`fork_session`、`reset_for_new`）、`crates/arbitrate-agent/tests/session_runtime.rs`：将 `self.tools.wait_tasks_idle().await` 统一前置到 `ensure_switch_ready()`（及令牌/`--no-save` 校验）之后、`sync_parent_before_switch` / `reload_skills` / `make_checkpoint` / `store.create*` / `SessionEndEvent` / `tracker` 读改之前，并在 `apply_compact_summary` 与 `reset_for_new` 等待后复查 `cancel.is_cancelled()`，防止遗弃托管任务导致用量撕裂、`SessionEnd` 抢跑或取消残留空会话文件 | `session_runtime` 31/31 通过（新增 `session_switches_wait_for_managed_tasks_before_handoff_and_session_end` 覆盖 `fork_session`、`apply_compact_summary`、`reset_for_new` 取消与正常切换顺序） |
| M4-2-C04 | `crates/arbitrate-agent/src/subagent/mod.rs`（`Manager::start`）：在插入 `self.active` 后立即构造 RAII `ActiveGuard`，正常/父取消返回时经 `disarm()` 移除并读取 `killed`，直接调用方丢弃 `spawn` future 时在 `Drop` 中自动调用 `cancel.cancel()` 并移除活跃表项，避免子代理失去取消与 `active_count()` 永久泄漏 | `arbitrate-agent --lib` 9/9 通过（新增 `dropping_direct_spawn_future_cancels_runner_and_clears_active_count`） |
| M4-2-C05 | `tests/cli_session_nosave.rs`（`no_save_executes_parent_tools_without_agent_and_preserves_three_trees_including_agents_and_hooks`）：当 `populated == true` 时在 `-tools agent` 拒收子命令上同步传入 `TEST_HOOK_CHILD=1`，避免 Windows CI 在 `gate.load_hooks` 校验阶段调用真实 `bash -n -c` | `cli_session_nosave` 12/12 通过；Windows 原生复验留待 CI |

- **未解决 P0/P1**：无
- **延后 P2**：无新增
- **本次未完成改动与清理情况**：无未完成改动，无残留临时文件。

## 验证结果

在 macOS arm64、Rust 1.90.0 上验证通过（最终基线 `f574ca38e00e92f63171178743b2ff7a68e2d2507c8620a3368ba9521744ad17`）：

| 检查 | 命令与范围 | 结果 |
| --- | --- | --- |
| 格式与 diff 空白检查 | `cargo fmt --check --all`、`git diff --check` | 通过（退出 0，最终基线） |
| 静态检查 | `cargo clippy --workspace --locked -- -D warnings` | 通过（退出 0，0 告警，最终基线） |
| 依赖图门禁 | `cargo test --locked --test dependency_graph -- -q`、`cargo test --locked --all-features --test dependency_graph -- -q` | 通过（默认与全特性各 9/9，最终基线） |
| 受影响套件最终复验 | `cargo test -p arbitrate-agent --lib --locked -- -q`（9 项）、`cargo test -p arbitrate-agent --test session_runtime --test subagent --locked -- -q`（31 + 19 项）、`cargo test --locked --test cli_session_nosave --test cli_subagent -- -q`（12 + 8 项）；前序基线 `601fe22d...` 已复验 `arbitrate-tools` 87 项、`arbitrate-agent` 全包 200 项及 `cli_{worktree,subagent,session_nosave,tui,json_ndjson}` 49 项（本轮未触及 `arbitrate-tools` 及其他 CLI 套件） | 通过（退出 0，本轮新增及受影响 79 项全过，0 失败，最终基线） |
| 全工作区门禁（未改动 crate 复用） | `cargo test --workspace --locked -- -q`（于基线 `30ada44f...` 执行 **1,864 passed; 0 failed; 8 ignored**；本轮仅改动 `arbitrate-agent` 与 `tests/cli_session_nosave.rs`，受影响套件已全量复验，最终全工作区三平台原生 CI 将随本次推送执行） | 通过（退出 0，新增 2 项回归用例全过） |

- **本地代码评审结论**：**通过**（无未解决 P0/P1）。
- **三平台原生 CI 与归档状态**：实现提交 `cf93b0e1e50cfd346a6805c890ef0b52ccf2f449`（修复首次推送 `07361c2` 在 Windows Clippy 中报出的 `crates/arbitrate-state/src/subagents.rs` `unused_mut` 告警）已通过 GitHub Actions Run `51551462032` 的 Linux（`159324302124`）、macOS（`159324302593`）与 Windows（`159324302605`）三平台原生全量 CI，归档见 [archive/m4-plan2-foreground-agents/README.md](../archive/m4-plan2-foreground-agents/README.md)。
