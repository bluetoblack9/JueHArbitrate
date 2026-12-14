# M2.3 Plan 6 交付归档

本批交付 `arbitrate-agent` 会话级 Agent 循环、提示组装与发送副本投影、生命周期钩子与 Shell 执行、受信任项目配置与审计、建议回复与请求期校准、文档 submit 路由、记忆钩子与观察队列、会话提炼与写回、计划桥接与取消收尾、工具摩擦统计及会话运行时装配。上游按本机覆盖文件 `UPSTREAM-REFERENCE.local.txt` 指向的 Seek 源码静态核对，锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`。

- 实施基线为 `d5add6f1cef87c41cb7599f0e6563ba8a238fab5`（PR #16）。完整评审修复提交为 `c2687135db0a4610c94dcb5c5b2afe834493fa9b`（Push CI `49230119600` 三平台通过），增量评审收尾修复后的最终实现提交为 `3fbfacf898386b104a74f96641636a7d511234bd`（排除文档的实现与测试摘要 `e59b274eefba70c1cea34f7e0719c79f736863fd4bcd7622d63bbc62ad11abbf`）。
- [代码评审记录](../../reviews/m2-plan6-agent-code-review.md)包含完整评审 4 项 P1 修复、增量评审 3 项 P2 修复、回归用例与完整验证结果（零遗留 P0/P1/P2）。
- [Plan 6 执行计划](../../superpowers/plans/2026-12-12-m2-plan6-agent.md) · [实际行为覆盖](../../superpowers/plans/2026-12-12-m2-plan6-agent.md#plan-6-实施覆盖) · [M2 测试矩阵](../../m2-test-matrix.md)

## 本机验证

在 macOS arm64（`aarch64-apple-darwin`）、Rust `1.90.0` 下对最终修复代码 `3fbfacf`（摘要 `e59b274e...`）执行。

| 门禁 | 结果 |
| --- | --- |
| `cargo fmt --check --all` 与 `git diff --check d5add6f` | 通过 |
| `cargo check --workspace --locked` | 通过 |
| `arbitrate-agent --all-targets` 与工作区严格 Clippy（`-D warnings`） | 通过 |
| `arbitrate-agent` 全包测试（21 个集成测试目标） | 114 通过，0 失败，0 忽略 |
| 根包集成测试（`agent_session_mcp`、`dependency_graph`、`event_fixtures`） | 12 通过（2 / 8 / 2），0 失败 |
| `arbitrate-tools` 回归测试（`contracts`、`plan_snapshot`、`registry_tools`） | 15 通过（1 / 7 / 7），0 失败 |
| `cargo test --workspace --locked -- -q`（含文档测试） | 主测试 1,185 通过（不含 `skill_and_mgr` 内部 6 次子进程单测），0 失败，5 项既有忽略项 |
| 冻结资产（`assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`、`tests/fixtures/events`） | 与基线 `d5add6f` 逐字节一致 |
| Windows 交叉检查 | 本机仅安装 macOS arm64 目标；Windows 原生构建与测试由下表原生 runner 验证 |

## 三平台原生 CI

最终实现提交 `3fbfacf898386b104a74f96641636a7d511234bd` 的 Push CI `49243430316` 全部通过。

| Runner | 原生 Job | 结果 |
| --- | --- | --- |
| `ubuntu-latest` | `151495284694` | 通过格式、严格 Clippy、工作区锁定测试、`cargo-deny` 和 `musl` 检查 |
| `macos-latest` | `151495284582` | 通过格式、严格 Clippy 和工作区锁定测试 |
| `windows-latest` | `151495283992` | 通过 Windows 原生构建、格式、严格 Clippy 和工作区锁定测试 |

## 接入边界

- 已同步更新 [M2 阶段契约 §3](../../plans/m2-headless-agent.md)，暴露 `SessionBuilder` / `SessionRuntime`、`TurnSink`、`ProjectGate`、`Router`、`MemoryHook`、`Distiller`、`PlanBridge` 等会话装配入口供 Plan 7 直接复用。
- Plan 7（M2.4–M2.5）负责真实 CLI 七条 provider 路由、参数与退出码、TTY 交互信任询问、会话选择与恢复、公开 `-json` NDJSON 协议、`-install`、Stub 与 M2 全量阶段验收。
- M3 接入 TUI 与交互式 `/distill` 审阅；M4 接入子代理与编排；M5 接入其他表面与 `-dream`；M6 按 D20 执行在线前缀缓存正对照。
