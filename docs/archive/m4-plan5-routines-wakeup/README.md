# M4 Plan 5 调度与执行归档

[执行计划](../../superpowers/plans/2026-12-27-m4-plan5-routines-wakeup.md) · [§3 行为覆盖记录](../../superpowers/plans/2026-12-27-m4-plan5-routines-wakeup.md#3-行为覆盖记录) · [独立代码评审](../../reviews/m4-plan5-routines-wakeup-code-review.md) · [迁移进度 §3.3](../../MIGRATION.md#33-m4) · [Schema §12](../../m2-state-schema.md#12-定时调度与运行记录m4-plan-5)

实现提交 `199127d9081bc738ea1fd9747225c61a84339439` 在 `arbitrate-tools` 内交付零常驻进程调度与执行核心（`routines::{schedule, job, flock, store, run, env, gc, notify, subprocess, trigger, tick}`）及一次性唤醒工具 `tools::wakeup`（`schedule_wakeup`，暂不在 `tools/session.rs` 注册，保持 `D15` 27 工具白名单与 `mcptool/bridge.rs` 保留名守卫，留归 Plan 6 接线），并同步回写 `docs/m2-state-schema.md` §9.1/§12。GitHub Actions 推送运行 `52218916169` 第 2 次尝试汇总通过（首次仅 macOS 在分配运行器阶段排队 15 分钟被取消，仅重试该平台，保留 Linux 与 Windows 首次通过结果；注：评审后新增测试使 Plan 5 10 份集成测试合计增至 44 项，详见代码评审记录）。

| 平台 | 原生检查 | 最终运行中的 Job |
| --- | --- | --- |
| Linux | 格式、严格 Clippy、全工作区测试、依赖审计（`cargo deny`）、musl 静态构建与冒烟通过（5m31s） | `161486044979` |
| macOS | 格式、严格 Clippy、全工作区测试通过（7m36s） | `161485997377` |
| Windows | 原生构建、格式、严格 Clippy、全工作区测试（含跨进程 `FileLock`、`merge_env` 大小写去重、`ProcessTree`）、运行中 CLI 替换与重启通过（10m11s） | `161485998994` |
