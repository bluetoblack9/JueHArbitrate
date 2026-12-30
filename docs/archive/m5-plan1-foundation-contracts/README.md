# M5 Plan 1 前置契约、依赖与底座准备归档

[执行计划](../../superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md) · [§3 行为覆盖记录](../../superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md#3-行为覆盖记录) · [代码评审](../../reviews/m5-plan1-foundation-contracts-code-review.md) · [迁移进度 §3.4](../../MIGRATION.md#34-m5)

实现提交 `ce557c5378f4eb1174d43e301a4a4c0f31680fa8` 对应 GitHub Actions 推送运行 [`52723028726`](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/52723028726)（第 1–2 次尝试中 `macos-latest` 因平台 runner 排队 15 分钟未分配到机器被取消，零步骤执行；第 3 次仅重跑失败任务后三平台全部通过）。Linux、macOS 和 Windows 均通过原生格式检查、严格 Clippy 和全工作区测试。

| 平台 | 原生 CI 结果 |
| --- | --- |
| Linux | 通过（Job `163201186249`，首次通过 `163173314458`，6m37s）。格式检查、严格 Clippy、全工作区测试、`cargo deny` 依赖审计（含纯 Rust `httpdate v1.0.4`）、musl 静态链接检查与冒烟全部通过。 |
| macOS | 通过（Job `163201184075`，8m28s）。原生格式检查、严格 Clippy 和全工作区测试全部通过。 |
| Windows | 通过（Job `163201268466`，首次通过 `163173314676`，16m37s）。原生构建、格式检查、严格 Clippy、全工作区测试及运行中 CLI 替换重启测试全部通过。 |
