# M4 工作编排阶段归档

2026-12-30，六份计划均已合入 `main`。各计划的 Linux、macOS、Windows 原生 CI 均通过。[迁移表 §3.3](../../MIGRATION.md#33-m4)逐项链接执行计划、行为覆盖记录和代码评审。

| 计划与验证归档 | 实现 SHA | PR | 合并 SHA |
| --- | --- | --- | --- |
| [1 工作树](../m4-plan1-worktree/README.md) | `6743c80` | #28 | `68bd140` |
| [2 代理定义与前台运行](../m4-plan2-foreground-agents/README.md) | `cf93b0e` | #29 | `3577353` |
| [3 后台、续作与交互](../m4-plan3-background-resume-tui/README.md) | `02fffef` | #30 | `7d1b726` |
| [4 目标循环与无人值守](../m4-plan4-goal-autopilot/README.md) | `d99b86b` | #33 | `d637709` |
| [5 调度与执行](../m4-plan5-routines-wakeup/README.md) | `199127d` | #32 | `c79b470` |
| [6 调度接线与阶段验收](../m4-plan6-scheduler-integration/README.md) | `3cbb5f9` | #34 | `d115b5b` |

## 签收范围与移交

Plan 6 将 Plan 4 的目标循环、无人值守执行与 Plan 5 的调度核心接通。跨进程联调、模板校验及空闲 tick 性能见[行为覆盖记录](../../superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md#3-行为覆盖记录)。

本次签收将 Plan 6 T8 的[三平台真实调度器手测](../../deferred.md#m4-收口核对)转为 TODO，解除原计划对阶段签收的阻塞。三个平台均未实测，保留原计划的验收标准和未勾选记录。

[M5](../../plans/m5-surfaces.md) 接手子代理 Web 面板、SSE、ACP 和真实语音输出。M4 的语音回调默认关闭。
