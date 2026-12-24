# M4 Plan 2 代理定义与前台运行归档

[执行计划](../../superpowers/plans/2026-12-23-m4-plan2-foreground-agents.md) · [§3 行为覆盖记录](../../superpowers/plans/2026-12-23-m4-plan2-foreground-agents.md#3-行为覆盖记录) · [代码评审](../../reviews/m4-plan2-foreground-agents-code-review.md) · [迁移进度 §3.3](../../MIGRATION.md#33-m4)

实现提交 `cf93b0e1e50cfd346a6805c890ef0b52ccf2f449`（在主实现提交 `07361c2` 基础上消除 Windows `subagents.rs` 的 `unused_mut` 告警）对应 GitHub Actions 推送运行 `51551462032`，第 1 次尝试即全部通过。Linux、macOS 和 Windows 均通过原生格式检查、严格 Clippy 和全工作区测试。

| 平台 | 原生 CI 结果 |
| --- | --- |
| Linux | 通过（Job `159324302124`）。格式检查、严格 Clippy、依赖审计、musl 静态链接检查与冒烟、全工作区测试全部通过。 |
| macOS | 通过（Job `159324302593`）。原生格式检查、严格 Clippy 和全工作区测试全部通过。 |
| Windows | 通过（Job `159324302605`）。原生格式检查、严格 Clippy、`agentsmgr`/`subagents` 原生路径与句柄行为及全工作区测试全部通过。 |
