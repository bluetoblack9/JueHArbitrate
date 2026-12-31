# M5 Plan 4 Dream 与 Benchmark 归档

[执行计划](../../superpowers/plans/2026-12-31-m5-plan4-dream-benchmark.md) · [实施与行为覆盖记录](../../superpowers/plans/2026-12-31-m5-plan4-dream-benchmark.md#实施与行为覆盖记录) · [代码评审与本地验证](../../reviews/m5-plan4-dream-benchmark-code-review.md) · [迁移进度 §3.4](../../MIGRATION.md#34-m5)

实现提交 `afdf129bdfcf05e5223f219a89e1f103ae8b35d0` 基于 `58cc119`。交付 `arbitrate -dream` 只读预览、`-dream-write` 显式维护、根会话自动 Dream 和 `-benchmark self-hosting|fim-patch` 隔离评测。评测在独立副本执行，持久会话保留原项目归属。

首版 `b13c151` 的 Windows 测试在持有写锁时读取锁文件失败。修复仅调整测试取快照的时机，保留子进程运行期间的写锁和完整目录比较。2026-12-31 的[修复版推送 CI 52977826726](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/52977826726) 三个平台均通过格式、严格 Clippy 和全工作区测试。

| 平台 | Job | 耗时 | 结果 |
| --- | --- | --- | --- |
| Linux | `164029342969` | 8 分 23 秒 | 通过，含依赖审计和 musl 静态二进制验证 |
| macOS | `164029342965` | 6 分 35 秒 | 通过 |
| Windows | `164029342286` | 14 分 12 秒 | 通过，含无盘续作回归、工作区构建及运行中 CLI 替换重启 |

Plan 8 复核各入口分发与共享会话启动。M6 负责真实模型评测和基线采集。读取报告时须同时核对 `status`、`thresholds_met` 和退出码，流内错误可能产生 `fail`、`true` 和退出码 0 的组合。第 6 轮起的增量命中率字段为 `cache_hit_ratio_after_turn_5`。

本归档记录实现提交的推送检查。PR 集成检查和合并状态以 GitHub 为准。
