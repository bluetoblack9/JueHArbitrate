# M5 Plan 5 远程控制面核心引擎（`controlplane` Core）归档

[执行计划](../../superpowers/plans/2026-12-31-m5-plan5-controlplane-core.md) · [§3 行为覆盖记录](../../superpowers/plans/2026-12-31-m5-plan5-controlplane-core.md#3-行为覆盖记录) · [代码评审](../../reviews/m5-plan5-controlplane-core-code-review.md) · [迁移进度 §3.4](../../MIGRATION.md#34-m5)

实现提交 `a7f6604a8539273c8693e3053b119d4ee84588ae`（含核心实现提交 `3e911d7` 与 Windows 1 MiB 主线程栈溢出修复 `a7f6604`）对应 GitHub Actions 推送运行 [`53005742591`](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/53005742591)，Linux、macOS 和 Windows 三个原生平台任务全部通过（macOS 首次因 runner 排队 15 分钟自动取消后经 `--failed` 单项重跑一次通过）。

| 平台 | 原生 CI 结果 |
| --- | --- |
| Linux | 通过（Job `164131698350`，8m11s）。格式检查、严格 Clippy、全工作区测试、`cargo deny` 依赖审计、musl 静态链接检查与冒烟全部通过。 |
| macOS | 通过（Job `164131695779`，9m00s）。原生格式检查、严格 Clippy 和全工作区测试全部通过。 |
| Windows | 通过（Job `164131697597`，16m44s）。原生构建、格式检查、严格 Clippy、全工作区测试（含 Windows Job Object 进程树清理、OS 文件锁哨兵与 `harness = false` 8 MiB 栈隔离）及运行中 CLI 替换重启测试全部通过。 |
