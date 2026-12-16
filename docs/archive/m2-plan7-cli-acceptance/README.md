# M2.4–M2.5 Plan 7 交付归档

实现提交为 `8e458e37a42fa21b050da6c966e0f15971dc140d`（在首轮三平台通过提交 `ebaa5fda732b3a4dff43677116cbb08a7ab3e1dd` 与完整评审修复提交 `ba592db0c1eebb07c726d06a28c0cd16ca4decb6` 基础上完成首次增量评审全部 P1/P2 修复与回归测试补齐），基线为 `92c167e`（PR #17）。已于 2026-12-16 经 [PR #18](https://github.com/bluetoblack9/JueHArbitrate/pull/18) 以 merge commit `db266c2f91a3490023afacf9eb2b8e16ac2275ea` 合入 `main`（归档刷新提交 `538401d` 亦通过 Push CI `49768319697` 与 PR CI `49768328677` 三平台全绿）。本地 Seek 只读参考锁定于 `cb27b90d2979f5f840526100b28ade586d034df9`。实现、构建与验证均未引入 Go 环境。

[Plan 7 执行计划](../../superpowers/plans/2026-12-14-m2-plan7-cli-acceptance.md) · [实施覆盖记录](../../superpowers/plans/2026-12-14-m2-plan7-cli-acceptance.md#实施覆盖记录) · [代码评审记录](../../reviews/m2-plan7-cli-acceptance-code-review.md) · [M2 测试矩阵](../../m2-test-matrix.md) · [接口契约](../../plans/m2-headless-agent.md)

## 验收范围

`arbitrate` 接通文本和 NDJSON 无头模式、七条模型服务路径、会话恢复与计划状态重放、附件、项目授权、显式安装及七组子命令。无盘验收检查空目录和预置可信数据两种情况，并核对真实回环请求。公开事件采用测试矩阵表 3 的十类投影。

| 阶段 | 复用证据 | 本批联合验证 |
| --- | --- | --- |
| M2.0 | [契约与测试底座](../m2-foundation-contracts/README.md) | 内部事件、公开输出、依赖图及冻结资产 |
| M2.1 | [会话与资产](../m2-plan2-session-assets/README.md)、[记忆与检查点](../m2-plan3-memory-checkpoint-skill/README.md) | 锁争用、提交边界、重启、附件重物化、导出、记忆、检查点与技能 |
| M2.2 | [工具基础](../m2-plan4-tools-foundation/README.md)、[工具与 MCP](../m2-plan5-tools-mcp/README.md) | 工具白名单、权限拒绝、可信 MCP、计划恢复与 Linux 沙箱入口 |
| M2.3 | [会话运行时](../m2-plan6-agent/README.md) | 预测校准、钩子、计费恢复、信号取消与资源回收 |

## 本机验证

macOS arm64，Rust 1.90.0。格式、严格 Clippy、`git diff --check` 和全特性依赖图 8 项均通过。`cargo test --workspace --locked -- -q` 在 `8e458e3` 统计为 1,307 项通过、0 项失败、6 项忽略（含完整评审新增 21 项及首次增量评审新增 3 项回归与覆盖用例）。冻结前端、许可证、NOTICE 和事件夹具相对基线无变化。本机未执行 Windows 交叉检查。

本机早期并发复跑出现过 `bgjob` 空输出。跟踪中一例子进程在自身清理前已收到 SIGKILL，发送方未确定。保留原断言并增强失败信息，后续全量复跑通过。

## 原生 CI

Push CI `49749303032`（`ubuntu-latest` `153256465366`、`macos-latest` `153256464807`、`windows-latest` `153256465269`）与 PR #18 CI `49749313867`（`ubuntu-latest` `153256498278`、`macos-latest` `153256498653`、`windows-latest` `153256498586`）在最终实现 SHA `8e458e37a42fa21b050da6c966e0f15971dc140d` 上均一次全绿通过（前序完整评审实现 `ba592db` 已通过 Push CI `49688438928` 与 PR CI `49688445120`，首版 `ebaa5fd` 已通过 Push CI `49571566657`）。

| Runner | 结果 | 额外验证 |
| --- | --- | --- |
| Linux | 格式、Clippy、工作区测试通过 | 依赖审计、musl 工作区检查、产品静态构建、ELF 无解释器和动态依赖、`-version` 冒烟通过 |
| macOS | 格式、Clippy、工作区测试通过 | 原生运行含 Unix 信号及回环验收 |
| Windows | 原生工作区构建、格式、Clippy、工作区测试通过 | PATH 使用替身。钩子验收用 Rust 子进程验证授权及注入，未验证本机 Bash 配置 |

首轮 CI `49561317421` 的 Linux 会话锁用例在 `session.rs:365` 失败，测试随后按生产锁守卫显式解锁。Windows 回环测试保留必要的系统变量。第二轮 `49567753779` 的 Windows Bash 钩子退出码为 1，改用可注入的进程执行器，产品默认执行器保持不变。

后续阶段入口和手工在线冒烟见[延后登记](../../deferred.md)。真实服务调用与在线计费未验证。
