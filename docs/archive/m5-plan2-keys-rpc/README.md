# M5 Plan 2 键位命令与 RPC 归档

[执行计划](../../superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md) · [§3 行为覆盖与验收矩阵](../../superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md#3-行为覆盖与验收矩阵) · [冷启动时限](../../superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md#冷启动时限调整2026-12-31) · [代码评审与本地验证](../../reviews/m5-plan2-keys-rpc-code-review.md) · [迁移进度 §3.4](../../MIGRATION.md#34-m5)

实现提交 `2e734a2acf3817b7d155bdff3b37c40b52efbce8` 基于 `49d92fd`，交付 `arbitrate keys`、`-rpc` 和 12 项只读资产方法。已复核与 Plan 3 的 ACP 分发优先级。HTTP 接入与服务注册分别由 Plan 6、7 负责。

2026-12-31 的[推送 CI 52910439482](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/52910439482) 首次运行通过。三个原生平台均通过格式、严格 Clippy 和全工作区测试。

| 平台 | Job | 耗时 | 结果 |
| --- | --- | --- | --- |
| Linux | `163806336666` | 7 分 29 秒 | 通过，含依赖审计与 musl 静态二进制验证 |
| macOS | `163806337142` | 8 分 03 秒 | 通过 |
| Windows | `163806336995` | 10 分 27 秒 | 通过，含工作区构建与运行中 CLI 替换重启 |

归档记录实现提交的推送检查。PR 集成检查和合并状态以 GitHub 为准。
