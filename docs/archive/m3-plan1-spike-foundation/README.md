# M3.0 Plan 1 交付归档

实现提交为 `ff800f534ede340888f8681da5a49ff87117bb69`。该提交对应 Push CI `49977542766`，Linux、macOS 和 Windows 原生门禁均通过。合并状态见[迁移记录](../../MIGRATION.md#32-m3)。

[Plan 1 执行计划](../../superpowers/plans/2026-12-16-m3-plan1-spike-foundation.md) · [实施覆盖与本地验收](../../superpowers/plans/2026-12-16-m3-plan1-spike-foundation.md#实施覆盖与本地验收记录) · [代码评审记录](../../reviews/m3-plan1-spike-foundation-code-review.md)

## 验收范围

完成纯 Rust 依赖门禁、Inline 终端运行时与安全恢复、Elm 状态与跨层端口、Markdown 和代码高亮技术验证。同时覆盖 Windows UNC 卷根保护、缓存计数重置、交互会话单写者锁与切换事务、无锁预测和 CLI 子命令缓冲输出。

## 本地验证

macOS arm64，Rust 1.90.0。格式检查、严格 Clippy 和工作区测试通过。全特性依赖图 9/9，最终 `session_runtime` 24/24。Inline Spike 冒烟在 debug 和 release 模式均通过。本地评审覆盖了检查点准备、会话发布和预测落盘三个阶段的取消竞态，具体回归用例见[代码评审记录](../../reviews/m3-plan1-spike-foundation-code-review.md)。

## 原生 CI

| Runner | Push CI `49977542766` |
| --- | --- |
| Linux | 格式、Clippy、工作区测试与依赖审计通过。musl 静态构建、`arbitrate` 版本检查和 `inline_spike --smoke` 通过。`readelf` 确认两个产物均无 `PT_INTERP` 和 `DT_NEEDED`。 |
| macOS | 格式、Clippy 与原生工作区测试通过。 |
| Windows | 原生构建、格式、Clippy 与工作区测试通过。 |

前一轮 CI `49972136926` 的 Windows job 中，两个新增用例读取独占锁文件时遇到系统错误 33。最终实现改为逐字节比较会话 `.jsonl`，并用文件元数据和竞争写入被拒绝验证锁仍有效。修正后的 Windows 原生验证通过。
