# M4 Plan 4 目标循环与无人值守归档

[执行计划](../../superpowers/plans/2026-12-27-m4-plan4-goal-autopilot.md) · [§3 行为覆盖记录](../../superpowers/plans/2026-12-27-m4-plan4-goal-autopilot.md#3-行为覆盖记录) · [代码评审记录](../../reviews/m4-plan4-goal-autopilot-code-review.md) · [迁移进度 §3.3](../../MIGRATION.md#33-m4)

实现提交 `d99b86b582a33f29435f64d99b69ea3630401586` 交付 `arbitrate goal run`、TUI `/goal` 和 `arbitrate autopilot run`。目标循环在同一会话追加工作轮，支持交互目标的保存与恢复。无人值守模式拆分任务，在独立 Git 工作树中并行执行，保留本地提交或工作现场供审阅。

本地 macOS arm64 的最终全工作区测试通过 2,000 项，忽略 8 项。该实现提交的 GitHub Actions push 运行 `52220579407` 在第 1 次尝试中通过全部三个原生任务。

| 平台 | 通过的原生检查 | Job |
| --- | --- | --- |
| Linux | 格式、严格 Clippy、全工作区测试、依赖审计、musl 静态构建与冒烟测试 | `161485303436` |
| macOS | 格式、严格 Clippy、全工作区测试 | `161485303452` |
| Windows | 原生构建、格式、严格 Clippy、全工作区测试、运行中 CLI 替换与重启 | `161485303150` |
