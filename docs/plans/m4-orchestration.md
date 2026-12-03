# M4 — 编排（subagent / worktree / goal / autopilot / cron）

> 状态：**占位概要**。详细工作拆分在本阶段开工前编写。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约隐含包含）。前置：M2（M3 面板占位在此注入实现）。

## 阶段概述

移植工作编排层 ~10.7k 行（粗估，含从 M2 移入的 wakeup）：subagent(3.1k) + agentsmgr/agentscli + worktree(805)/worktreecli + tools/{agent,enterworktree,exitworktree,wakeup} + goal(409) + autopilot(575) + routines(3.5k)/routinescli。wakeup 对外工具名为 schedule_wakeup，与 routines.Store、schedule 解析及 tick 引擎在本阶段一起交付；M2 的 24 个静态逻辑工具至此补齐为 28 个（MCP 动态工具另计）。

**核心约束**：子代理独立 session/预算/可选 worktree 隔离，**只有 summary 回传父级**（保前缀缓存）；权限单调收紧、深度=1；成本 roll-up 沿用锁定语义；agent 工具 ReadOnly → 同 turn 并发 fan-out；per-agent provider/model 路由；**零 daemon**——OS 调度器每分钟调 `arbitrate cron tick`（短路分发）；三输入源（cron create/schedule_wakeup/triggers JSON）+ env overlay + webhook 推送；启动 auto-tick 此时接入（-no-cron-tick）；deploy/ 调度模板 arbitrate 版（二进制名/路径 ~/.arbitrate 适配，原版保留）。

## 范围包

subagent · agentsmgr · agentscli · worktree · worktreecli · tools/{agent,enterworktree,exitworktree,wakeup} · goal · autopilot · routines · routinescli

上述 tools 路径是源码目录；四个工具的对外注册名依次为 agent、enter_worktree、exit_worktree、schedule_wakeup，白名单与注册验收使用对外名。

归属与接线：worktree/routines 及四个工具在 arbitrate-tools；subagent/goal/autopilot 上层编排在 arbitrate-agent，CLI 在 bin。routines 通过执行回调/子进程驱动任务，tools 禁依赖 agent；子代理走 tools 定义的 AgentSpawner。agent 工具 schema 按 M0 代理类型注册表在启动时确定性生成并冻结，不能写死为仅含内置类型的常量。

## 阶段末交付物

并行 worktree 子代理 fleet；goal 循环（便宜 judge 判定达标）；autopilot 无人值守（decompose→fleet→commit→push）；cron 全链路；arbitrate-agent 注入 AgentSpawner 替换 M2 占位；M3 面板接实。

## 验收概要

- Rust subagent/goal/autopilot/routines 单元与集成测试全绿；使用 Rust mock provider、固定时钟和进程替身，不运行上游测试或二进制
- mock provider 下 goal judge 达标停止；双 subagent 并行 worktree 无碰撞、成本汇总正确、权限不可放松
- schedule_wakeup 创建一次性任务 → 持久化 → 到期 tick 执行 → 成功后删除；覆盖重启、并发登记与失败行为；只在 Store 可用时按 Go 规则注册工具
- 自定义 agent 类型出现在动态 schema 的 enum/描述；同配置跨启动、同会话跨 turn 字节一致；完整注册表满足 Rust 契约清单，M2 延后四工具全部实现
- Rust 测试创建 job/子代理/worktree 状态并验证重启恢复、取消、孤儿回收；不使用或迁移旧 Go 记录
- 用 Rust benchmark 测量 cron tick 冷启动，按预注册的 Rust 性能预算判定；三平台调度模板实测

## 关键风险

并发/取消语义；worktree git 操作边界；权限收紧校验遗漏。对策：Rust 并发/取消场景测试与权限矩阵回归，上游源码仅作静态参考。
