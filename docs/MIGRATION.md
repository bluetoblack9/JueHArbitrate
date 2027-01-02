# MIGRATION.md — 迁移进度与 Go → Rust 模块映射

> **定位**：全项目唯一实时进度、开工入口与上游包级导航入口。
> **上游核对与行为覆盖记录原则**：下表上游路径是**导航起点而非阅读上限**——编写与实施子计划时从映射路径起读，遇到跨包调用、配置解析、同包测试、fixture 或上游 `docs/prd/` 设计文档时沿引用核对（避免漫无目的地重扫无关阶段）。每个子计划在签收前须复用既有测试矩阵（如 [m2-test-matrix.md](m2-test-matrix.md)）或在子计划文档内形成一份可复用的行为覆盖记录：**「上游测试或设计锚点 → 对应 Rust 验收用例（或已登记的偏差与负责阶段）」**（覆盖该计划全部上游模块细节，如 Plan 2 除会话/资产外须覆盖 `sessionexport` 的工具摘要折叠、Unicode 截断、内嵌代码围栏等场景）；归档 README 仅链接该记录并附实际 CI 证据，里程碑收口直接汇总核对。参照上游固定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（[UPSTREAM-REFERENCE.txt](../UPSTREAM-REFERENCE.txt)）。

## 1. 主阶段与当前进度总览

- 状态口径区分：**待开工** → **进行中** → **CI 已通过（待合并，实现 SHA ...）** → **已签收（PR #N，合并 SHA ...）**。实时进度与当前开工入口统一维护于本节与 §3，其他文档不再重复手写副本。

| 阶段 / 计划 | 主题 | 状态 | 签收记录 / 详细计划 |
| --- | --- | --- | --- |
| **M0** | 脚手架 + `arbitrate-core`（15 叶子包） | **已签收** | `527ec07` · [plans/m0-scaffold-core.md](plans/m0-scaffold-core.md) · [归档](archive/m0-plan4/README.md) |
| **M1** | Provider 层（`deepseek` + `llm` + `opencatalog`） | **已签收**（8 项手工在线门控未验证） | PR #9 `a9cb906` · [plans/m1-providers.md](plans/m1-providers.md) · [契约](m1-provider-contract.md) |
| **M2.0（Plan 1）** | 前置契约、Schema 规范、依赖锁定、测试底座 | **已签收** | PR #10 `8c25b9b`（冻结实现 `63c5cf9`）· [m2-state-schema.md](m2-state-schema.md) · [m2-test-matrix.md](m2-test-matrix.md) · [归档](archive/m2-foundation-contracts/README.md) |
| **M2.1（Plan 2 / Plan 3）** | 批 A：Plan 2（`assets`/`session`/`sessionexport`）+ Plan 3（`memory`/`checkpoint`/`skill`） | **已签收** | PR #12 `6420715`（Plan 2，冻结实现 `1abbd12`）· PR #13 `90e51ac`（Plan 3，冻结实现 `dc9409d`）· [plans/m2-headless-agent.md](plans/m2-headless-agent.md) §M2.1 · [Plan 2 归档](archive/m2-plan2-session-assets/README.md) · [Plan 3 归档](archive/m2-plan3-memory-checkpoint-skill/README.md) |
| **M2.2（Plan 4 / Plan 5）** | 批 B：Plan 4（B1 权限与底座）+ Plan 5（B2 24 工具 + B3 MCP） | **已签收** | PR #15 `efbdf41` · PR #16 `d5add6f` · [plans/m2-headless-agent.md](plans/m2-headless-agent.md) §M2.2 |
| **M2.3（Plan 6）** | 批 C：`arbitrate-agent`（循环/hooks/suggester/fileroute/distill/friction） | **已签收（PR #17，合并 SHA `92c167e`）** | [Plan 6 执行计划](superpowers/plans/2026-12-12-m2-plan6-agent.md) · [plans/m2-headless-agent.md](plans/m2-headless-agent.md) §M2.3 · [归档](archive/m2-plan6-agent/README.md) |
| **M2.4–M2.5（Plan 7）** | 批 D：Headless CLI、7 子命令、`-install`、Stub 与 M2 全量阶段验收 | **已签收（PR #18，合并 SHA `db266c2`）** | 冻结实现 `8e458e3`（`live_deepseek_smoke` 手工在线门控未验证）· [Plan 7 执行计划](superpowers/plans/2026-12-14-m2-plan7-cli-acceptance.md) · [M2 全阶段覆盖汇总](m2-test-matrix.md#m2-全阶段覆盖核对与签收汇总) · [代码评审](reviews/m2-plan7-cli-acceptance-code-review.md) · [归档](archive/m2-plan7-cli-acceptance/README.md) |
| **M3** | TUI + `clipimage` + `skilldistill` + `upgrade` | **已签收**（补验 PR #26，合并 SHA `361cf2e`，仅[真实终端手测](deferred.md#m3-收口核对)延后） | [M3 阶段文档](plans/m3-tui.md) · [验收矩阵](m3-test-matrix.md) · [子计划进度](#32-m3) |
| **M4** | 编排（`subagent`/`worktree`/`goal`/`autopilot`/`routines` + 4 工具 + CLI） | **已签收**（Plan 1–6 均已合入，[三平台真实调度器手测](deferred.md#m4-收口核对)延后） | [阶段文档](plans/m4-orchestration.md) · [子计划进度](#33-m4) · [阶段归档](archive/m4/README.md) |
| **M5** | 表面与运维（`rpc`/`acp`/`controlplane`/`servecli`/`keyscli`/`dream`/`benchmark`） | 进行中（Plan 1 CI 已通过，待合并） | [plans/m5-surfaces.md](plans/m5-surfaces.md) · [子计划进度](#34-m5) |
| **M6** | Rust 全量验收、缓存正对照与三平台发布构建 | 占位概要 | [plans/m6-acceptance-release.md](plans/m6-acceptance-release.md) |

**当前开工入口**　[M5 表面与运维](plans/m5-surfaces.md)阶段拆分与冻结前端契约清单已完成冻结，当前实施入口为 [M5 Plan 1 前置契约、依赖与底座准备](superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md)。[M3 真实终端](deferred.md#m3-收口核对)与 [M4 真实调度器](deferred.md#m4-收口核对)手测分别保留为 TODO，均未实测，不阻塞 M5。

## 2. 已签收模块映射（M0 + M1 + M2.0）

| 上游 Go 包 | Rust Crate / 模块 | 阶段 | 状态 |
| --- | --- | --- | --- |
| `internal/{paths,config,pricing,budget,cache,childenv,pathop,diff,frontmatter,imgrefs,filerefs,keymap,i18n,projectmd,agenttypes}` | `crates/arbitrate-core/src/*`（含 `types.rs`；M2.0 补 `project_mcp_json` / `canonical_project_root`） | M0 / M2.0 | 已签收 |
| `pkg/deepseek`（含 stream/retry/files/fim/search/vision/asr/tts/resolve） | `crates/arbitrate-deepseek/src/*`（M2.0 补 `OwnedFileResolver`） | M1 / M2.0 | 已签收 |
| `pkg/llm` + `internal/opencatalog` | `crates/arbitrate-llm/src/*`（M2.0 补空 key 省略与默认 `Authorization` 隔离） | M1 / M2.0 | 已签收 |
| 跨层解耦契约 + 测试底座 | `arbitrate-state::{checkpoint,skillmgr}`、`arbitrate-tools::{callbacks,spawner}`、`tests/support/`、`src/bin/mcp-mock.rs` | M2.0 | 已签收 |

## 3. 子计划进度与模块映射

> 下表列出各子计划的**上游起读入口**（含关键同包测试文件）；实施中遇到跨包调用、配置解析、fixture 或上游 `docs/prd/` 时沿引用核对。

### 3.1 M2（Plan 2 – Plan 7）

| 子计划 | 上游 Go 起读入口（位于 `UPSTREAM-REFERENCE.txt` `local_reference`） | 目标 Rust 路径 | 状态 | 规范与测试锚点 |
| --- | --- | --- | --- | --- |
| **Plan 2**（M2.1 上） | `internal/assets`、`internal/session`、`internal/sessionexport`（含工具摘要折叠、Unicode 截断、内嵌代码围栏等导出单测） | `crates/arbitrate-state/src/{atomic,assets,session/*}.rs`<br>`crates/arbitrate-surfaces/src/sessionexport.rs` | **已签收（PR #12，合并 SHA `6420715`）** | [m2-state-schema.md](m2-state-schema.md) §1/§2/§7/§9、[m2-test-matrix.md](m2-test-matrix.md) `#1`/`#2`/`#6`/`#7`、[Plan 2 覆盖记录](superpowers/plans/2026-12-03-m2-plan2-session-assets.md)、[归档](archive/m2-plan2-session-assets/README.md) |
| **Plan 3**（M2.1 下） | `internal/memory`（存储与 soul 子集）、`internal/checkpoint`、`internal/skill`、`internal/skillmgr`、`internal/skillstats` | `crates/arbitrate-state/src/{memory,soul,checkpoint,skill,skillmgr,skillstats}.rs` | **已签收（PR #13，合并 SHA `90e51ac`）** | [m2-state-schema.md](m2-state-schema.md) §1/§3/§4/§5/§7/§9、[m2-test-matrix.md](m2-test-matrix.md) `#3`/`#4`/`#6`/`#8`、[Plan 3 覆盖记录](superpowers/plans/2026-12-03-m2-plan3-memory-checkpoint-skill.md)、[归档](archive/m2-plan3-memory-checkpoint-skill/README.md) |
| **Plan 4**（M2.2 上） | `internal/permission`、`internal/askuser`、`internal/sandbox`、`internal/bgjob`、`internal/fsobserve`、`internal/lspclient`、`internal/tools`（核心/注册表/repeatguard） | `crates/arbitrate-tools/src/{cancel,permission,askuser,sandbox,bgjob,fsobserve,lspclient,registry,repeatguard}.rs` | **已签收（PR #15，合并 SHA `efbdf41`）** | [plans/m2-headless-agent.md](plans/m2-headless-agent.md) §B1、[m2-test-matrix.md](m2-test-matrix.md) `#9`、[Plan 4 覆盖记录](superpowers/plans/2026-12-07-m2-plan4-tools-foundation.md)、[归档](archive/m2-plan4-tools-foundation/README.md) |
| **Plan 5**（M2.2 下） | `internal/tools/{read,grep,listdir,write,edit,bash,git,webfetch,websearch,think,fimcomplete,askuser,monitor,propose,plan,references,skilltool,skillinstall,memorytool,mcptool}`、`internal/mcpconfig`、`pkg/mcp`（含 `docs/prd/feature-mcp-client.md` 提示优先级） | `crates/arbitrate-tools/src/{tools/*,mcpconfig,mcp,mcptool}.rs` | **已签收（PR #16，合并 SHA `d5add6f`）** | [Plan 5 执行计划](superpowers/plans/2026-12-10-m2-plan5-tools-mcp.md)、[plans/m2-headless-agent.md](plans/m2-headless-agent.md) §B2–§B3、[m2-state-schema.md](m2-state-schema.md) §6/§8、[m2-test-matrix.md](m2-test-matrix.md) `#2`/`#4`/`#5`/`#9`/`#10`、[代码评审](reviews/m2-plan5-tools-mcp-code-review.md)、[归档](archive/m2-plan5-tools-mcp/README.md) |
| **Plan 6**（M2.3） | `internal/hooksconfig`、`internal/hooks`、`internal/sysprompt`、`internal/suggester`、`internal/fileroute`、`internal/memory/{hook,distill}.go`、`pkg/agent`、`internal/friction` | `crates/arbitrate-agent/src/{hooksconfig,hooks,sysprompt,suggester,fileroute,memory_hook,distill,agent,events,translate,friction,plan_bridge,session}.rs` | **已签收（PR #17，合并 SHA `92c167e`）** | [Plan 6 执行计划](superpowers/plans/2026-12-12-m2-plan6-agent.md)、[plans/m2-headless-agent.md](plans/m2-headless-agent.md) §M2.3、[m2-state-schema.md](m2-state-schema.md) §6、[m2-test-matrix.md](m2-test-matrix.md) 表 2 / `#5`/`#11`、[代码评审](reviews/m2-plan6-agent-code-review.md)、[归档](archive/m2-plan6-agent/README.md) |
| **Plan 7**（M2.4 + M2.5） | `cmd/seek/{main,setup,visioninput,pathprompt,hooks_trust}.go` 及同包 CLI 测试（`cmd/seek/{main,envgate,fileresolve,hooks_trust,json,pathprompt,setup,tools_flag,visioninput}_test.go`）、`internal/{sessioncli,memorycli,checkpointcli,skillcli,hookscli}` | `src/{main.rs,lib.rs,cli/*}`、`tests/{cli_*,m2_*,sandbox_trampoline}.rs` | **已签收（PR #18，合并 SHA `db266c2`）** | [覆盖记录](superpowers/plans/2026-12-14-m2-plan7-cli-acceptance.md#实施覆盖记录)、[代码评审](reviews/m2-plan7-cli-acceptance-code-review.md)、[归档](archive/m2-plan7-cli-acceptance/README.md)、[cli-source-audit.md](cli-source-audit.md)、[plans/m2-headless-agent.md](plans/m2-headless-agent.md) §D–§M2.5、[m2-test-matrix.md](m2-test-matrix.md) 表 1–3 / `#1`–`#12` |

### 3.2 M3

| 子计划 | 本地 Seek 起读入口 | 目标 Rust 路径 | 状态 | 规范与测试锚点 |
| --- | --- | --- | --- | --- |
| **Plan 1**（M3.0） | `internal/tui/{run,view,update_agent,commands}.go`、`internal/tui/{chunk,approval,render,commands,mode}_test.go`、`internal/pathop/{pathop_common,pathop_test}.go`、`cmd/seek/main.go` | `crates/arbitrate-tui/`、`arbitrate-core::{pathop,cache}`、`arbitrate-agent::session`、`arbitrate-state::session`、`arbitrate-tools`、`src/cli/{args,install,subcommands}` | **已签收（PR #21，合并 SHA `d9e3e37`）** | [执行计划](superpowers/plans/2026-12-16-m3-plan1-spike-foundation.md) · [行为覆盖](superpowers/plans/2026-12-16-m3-plan1-spike-foundation.md#实施覆盖与本地验收记录) · [代码评审](reviews/m3-plan1-spike-foundation-code-review.md) · [归档](archive/m3-plan1-spike-foundation/README.md) |
| **Plan 2**（M3.1） | `internal/upgrade`、`internal/clipimage`、`internal/tui/{upgradecheck,paste}.go`、`cmd/seek/{main,pathprompt}.go` | `src/upgrade/`、`RELEASE-CHANNEL.json`、`src/cli/{mod,upgrade,pathprompt}.rs`、`crates/arbitrate-tui/src/clipimage.rs` | **已签收（PR #22，合并 SHA `cefdbe5`）** | [执行计划](superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md) · [行为覆盖](superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#实施覆盖与验证) · [代码评审](reviews/m3-plan2-upgrade-clipboard-path-code-review.md) · [归档](archive/m3-plan2-upgrade-clipboard-path/README.md) |
| **Plan 3**（M3.2） | `internal/skilldistill/`、`internal/skillcli/drafts.go`、`cmd/seek/main.go` | `crates/arbitrate-agent/src/{skilldistill/,session.rs}`、`crates/arbitrate-state/src/skill_distill_state.rs`、`src/cli/subcommands/skill.rs` | **已签收（PR #23，合并 SHA `a794b82`）** | [执行计划](superpowers/plans/2026-12-18-m3-plan3-skilldistill.md) · [行为覆盖](superpowers/plans/2026-12-18-m3-plan3-skilldistill.md#实施覆盖与本地验证) · [代码评审](reviews/m3-plan3-skilldistill-code-review.md) · [归档](archive/m3-plan3-skilldistill/README.md) |
| **Plan 4**（M3.3） | `internal/tui/{model,run,view,update,update_agent,update_key,update_menu,paste,filepicker,styles,statusbar,summary}.go`、`internal/keymap/`、`cmd/seek/main.go` | `crates/arbitrate-tui/` | **已签收（PR #24，合并 SHA `265ae1f`）** | [执行计划](superpowers/plans/2026-12-19-m3-plan4-tui-engine.md) · [行为覆盖](superpowers/plans/2026-12-19-m3-plan4-tui-engine.md#实施覆盖与本地验证) · [代码评审](reviews/m3-plan4-tui-engine-code-review.md) · [归档](archive/m3-plan4-tui-engine/README.md) |
| **Plan 5**（M3.4–M3.5） | `internal/tui/{commands,update_modal,update_menu,update_agent,distill,distill_skill,run}.go`、`internal/memory/hook.go`、`cmd/seek/main.go`、`docs/guide-windows.md` | `crates/arbitrate-tui/`、`arbitrate-agent::{agent,session,plan_bridge,fileroute}`、`arbitrate-core::{imgrefs,filerefs}`、`src/cli/`、`src/upgrade/` | **已签收（PR #25，合并 SHA `22d1b91`）**。[补验](m3-test-matrix.md#收口补验) PR #26，合并 SHA `361cf2e`。真实终端手测延后 | [执行计划](superpowers/plans/2026-12-20-m3-plan5-tui-integration.md) · [行为覆盖](superpowers/plans/2026-12-20-m3-plan5-tui-integration.md#实施覆盖与验证记录) · [代码评审](reviews/m3-plan5-tui-integration-code-review.md) · [归档与手测](archive/m3-plan5-tui-integration/README.md) |

### 3.3 M4

[阶段拆分](plans/m4-orchestration.md#2-六份执行计划)列出各计划的上游起读入口、前置依赖及验收重点。以下状态对应具体执行计划。

| 子计划 | 主要 Rust 落点 | 状态 |
| --- | --- | --- |
| [Plan 1 工作树](superpowers/plans/2026-12-22-m4-plan1-worktree.md) | `arbitrate-core` 项目路径、`arbitrate-state` 归属记录与租约、`arbitrate-tools` 工作树管理与工具、`arbitrate-agent` 会话装配、根 CLI、TUI 工作树面板 | **已签收（PR #28，合并 SHA `68bd140`）** · [行为覆盖](superpowers/plans/2026-12-22-m4-plan1-worktree.md#3-行为覆盖记录) · [代码评审](reviews/m4-plan1-worktree-code-review.md) · [归档](archive/m4-plan1-worktree/README.md) |
| [Plan 2 代理定义与前台运行](superpowers/plans/2026-12-23-m4-plan2-foreground-agents.md) | `arbitrate-core` 类型注册表、`arbitrate-state` 定义管理与子会话记录、`arbitrate-tools`、`arbitrate-agent`、根 CLI | **已签收（PR #29，合并 SHA `3577353`）** · [行为覆盖](superpowers/plans/2026-12-23-m4-plan2-foreground-agents.md#3-行为覆盖记录) · [代码评审](reviews/m4-plan2-foreground-agents-code-review.md) · [归档](archive/m4-plan2-foreground-agents/README.md) |
| [Plan 3 后台、续作与交互](superpowers/plans/2026-12-24-m4-plan3-background-resume-tui.md) | `arbitrate-core`、`arbitrate-state`、`arbitrate-tools`、`arbitrate-agent`、根 CLI、TUI 子代理面板 | **已签收（PR #30，合并 SHA `7d1b726`）** · [行为覆盖](superpowers/plans/2026-12-24-m4-plan3-background-resume-tui.md#3-行为覆盖记录) · [代码评审](reviews/m4-plan3-background-resume-tui-code-review.md) · [归档](archive/m4-plan3-background-resume-tui/README.md) |
| [Plan 4 目标循环与无人值守](superpowers/plans/2026-12-27-m4-plan4-goal-autopilot.md) | `arbitrate-agent` 目标循环、拆分与并发执行、`arbitrate-tools` 子任务隔离与本地提交、根 CLI、TUI 目标控制 | **已签收（PR #33，合并 SHA `d637709`）** · [行为覆盖](superpowers/plans/2026-12-27-m4-plan4-goal-autopilot.md#3-行为覆盖记录) · [代码评审](reviews/m4-plan4-goal-autopilot-code-review.md) · [归档](archive/m4-plan4-goal-autopilot/README.md) |
| [Plan 5 调度与执行](superpowers/plans/2026-12-27-m4-plan5-routines-wakeup.md) | `arbitrate-tools` 调度、记录与唤醒工具 | **已签收（PR #32，合并 SHA `c79b470`）** · [行为覆盖](superpowers/plans/2026-12-27-m4-plan5-routines-wakeup.md#3-行为覆盖记录) · [代码评审](reviews/m4-plan5-routines-wakeup-code-review.md) · [归档](archive/m4-plan5-routines-wakeup/README.md) |
| [Plan 6 调度接线与阶段验收](superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md) | `arbitrate-tools`、根 CLI、TUI、调度模板和集成测试 | **已签收（PR #34，合并 SHA `d115b5b`）** · [行为覆盖](superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md#3-行为覆盖记录) · [代码评审](reviews/m4-plan6-scheduler-integration-code-review.md) · [归档](archive/m4-plan6-scheduler-integration/README.md) |

### 3.4 M5

[阶段拆分](plans/m5-surfaces.md#2-工作分解wbs)与[依赖波次](plans/m5-surfaces.md#7-依赖与并行开发顺序)列出 M5 八份子计划的上游起读入口、前置依赖与验收边界。以下状态对应具体执行计划。

| 子计划 | 主要 Rust 落点 | 状态 |
| --- | --- | --- |
| [Plan 1 前置契约、依赖与底座准备](superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md) | 工作区依赖与 `feishu` 特性门禁、`arbitrate-core::paths`、`arbitrate-surfaces::{rpc,controlplane}` 骨架、根 CLI 共享分发与退出码通道、Schema §13 | **CI 已通过（待合并，实现 SHA `ce557c5`）** · [行为覆盖](superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md#3-行为覆盖记录) · [代码评审](reviews/m5-plan1-foundation-contracts-code-review.md) · [归档](archive/m5-plan1-foundation-contracts/README.md) |
| [Plan 2（M5.1 批 A：`keys` + `-rpc` + 12 只读 RPC）](superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md) | `arbitrate-surfaces::rpc`、`src/cli/{rpc.rs,subcommands/keys.rs}` | **CI 已通过（待合并，实现 SHA `2e734a2`）** · [行为覆盖](superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md#3-行为覆盖与验收矩阵) · [代码评审](reviews/m5-plan2-keys-rpc-code-review.md) · [归档](archive/m5-plan2-keys-rpc/README.md) |
| [Plan 3（M5.2 批 B：ACP 协议与 `arbitrate acp`）](superpowers/plans/2026-12-30-m5-plan3-acp.md) | `arbitrate-surfaces::acp`、`arbitrate-agent::session`、根 CLI `acp` 车道 | **CI 已通过（待合并，实现 SHA `d0f1b0e`）** · [行为覆盖](superpowers/plans/2026-12-30-m5-plan3-acp.md#3-行为覆盖记录) · [代码评审](reviews/m5-plan3-acp-code-review.md) · [归档](archive/m5-plan3-acp/README.md) |
| [Plan 4（M5.3 批 C：`-dream` + `-benchmark`）](superpowers/plans/2026-12-31-m5-plan4-dream-benchmark.md) | `arbitrate-agent::{dream,dream_auto,session}`、`src/cli/{dream,benchmark}.rs` | **CI 已通过（待合并，实现 SHA `afdf129`）** · [行为覆盖](superpowers/plans/2026-12-31-m5-plan4-dream-benchmark.md#实施与行为覆盖记录) · [代码评审](reviews/m5-plan4-dream-benchmark-code-review.md) · [归档](archive/m5-plan4-dream-benchmark/README.md) |
| [Plan 5（M5.4a 批 D1：`controlplane` 核心引擎）](superpowers/plans/2026-12-31-m5-plan5-controlplane-core.md) | `arbitrate-surfaces::controlplane::{frontend,fake,bindings,executor,router,serve}` | **CI 已通过（待合并，实现 SHA `a7f6604`）** · [行为覆盖](superpowers/plans/2026-12-31-m5-plan5-controlplane-core.md#3-行为覆盖记录) · [代码评审](reviews/m5-plan5-controlplane-core-code-review.md) · [归档](archive/m5-plan5-controlplane-core/README.md) |
| [Plan 6（M5.4b 批 D2：`WebFrontend` 全套）](superpowers/plans/2027-01-01-m5-plan6-webfrontend.md) | `arbitrate-surfaces::controlplane::{web*, frontend, router}` | **已签收（PR #41，合并 SHA `72aabcf`）** · [行为覆盖](superpowers/plans/2027-01-01-m5-plan6-webfrontend.md#5-实施与行为覆盖记录) · [代码评审](reviews/m5-plan6-webfrontend-code-review.md) · [归档](archive/m5-plan6-webfrontend/README.md) |
| [Plan 7（M5.5 批 E：`VoiceFrontend` + `Speaker` + `feishu` + `servecli`）](superpowers/plans/2027-01-01-m5-plan7-serve.md) | `arbitrate-surfaces::controlplane::{voice,speaker,feishu}`、`src/cli/subcommands/serve.rs`、部署样例 | **CI 已通过（待合并，实现 SHA `b655156`）** · [行为覆盖](superpowers/plans/2027-01-01-m5-plan7-serve.md#5-实施覆盖记录) · [代码评审](reviews/m5-plan7-serve-code-review.md) · [归档](archive/m5-plan7-serve/README.md) |
| Plan 8（M5.6 阶段集成验收与收口） | 五入口联调、组合路由与全工作区阶段收口 | 待开工 |

## 4. 后续阶段目录索引（M3 – M6，已核对上游实际路径）

- **M3（TUI + Upgrade）**：`internal/tui` 与 `internal/keymap` 的交互渲染 → `crates/arbitrate-tui/`，`internal/clipimage` → `crates/arbitrate-tui/src/clipimage.rs`，`internal/skilldistill` → `crates/arbitrate-agent/src/skilldistill/`，`internal/upgrade`（含 `checkcache.go` / `checkcache_test.go`）→ `src/upgrade/` 与 `RELEASE-CHANNEL.json`。`cmd/seek/{main,pathprompt}.go` 与 `internal/skillcli/drafts.go` 的交互、升级参数、PATH 提示及草案差异接线归 `src/cli/`，M3.0 的前置扩展归 `arbitrate-core::pathop` 与 `arbitrate-agent::session`。详见 [M3 阶段文档](plans/m3-tui.md)。
- **M4（编排）**：`internal/subagent`、`internal/worktree`、`internal/goal`、`internal/autopilot`、`internal/routines`、`internal/agentsmgr`、`internal/{agentscli,worktreecli,routinescli}`、`internal/tools/{agent,enterworktree,exitworktree,wakeup}` 及 `cmd/seek/{subagent_route_test,subagent_transcript_test}.go` → `arbitrate-tools` / `arbitrate-agent` / 根 CLI，详见 [plans/m4-orchestration.md](plans/m4-orchestration.md)。
- **M5（表面 + 运维）**：`internal/rpc`、`internal/acp`、`internal/controlplane`、`internal/{servecli,keyscli}`、`internal/memory/dream.go`、`cmd/seek/{dream.go,benchmark.go,benchmark_test.go,acp_test.go}` → `crates/arbitrate-surfaces/`、根 CLI，详见 [plans/m5-surfaces.md](plans/m5-surfaces.md)。
- **M6（全量验收 + 发布）**：Rust eval/benchmark、缓存正对照、三平台发布构建，详见 [plans/m6-acceptance-release.md](plans/m6-acceptance-release.md)。

## 5. 状态回写与契约同步约定（与 `AGENTS.md` 对齐）

1. **三平台原生 CI 通过后、发 PR 前**：在功能分支将 **§3 对应子计划行**的状态更新为 **`CI 已通过（待合并，实现 SHA ...）`**，确保该子计划的「上游测试或设计锚点 → Rust 用例 / 已登记偏差」行为覆盖记录已落盘于既有测试矩阵或子计划文档，并编写 `docs/archive/<batch>/README.md`（仅链接该覆盖记录与计划原件并附实际 CI 证据）；凡涉及任何全局契约或跨层接口变更的，在**变更发生的同一 PR** 立即同步回写对应的权威文档（全局契约回写 [seek-rust-rewrite-plan.md](seek-rust-rewrite-plan.md) Global Constraints，跨模块决策回写 [DECISIONS.md](DECISIONS.md)，存储 Schema 回写 [m2-state-schema.md](m2-state-schema.md)，阶段契约回写 `docs/plans/m*.md` §3）。
2. **PR 合并进 `main` 后**：在后续同步或收口提交中将 **§3 对应子计划行**补记为 **`已签收（PR #N，合并 SHA ...）`**；对于包含多个子计划的阶段（如 M2.1 含 Plan 2 与 Plan 3、M2.2 含 Plan 4 与 Plan 5），部分子计划合入时可将 **§1 阶段汇总行**标为「进行中（含已完成子计划说明）」，待该阶段**全部子计划签收后**再将 §1 对应阶段汇总行更新为 **`已签收`**。
3. **大里程碑收口时**（如 M2.5、M3、M4）：**汇总各子计划行为覆盖记录并复用现有测试矩阵（如 [m2-test-matrix.md](m2-test-matrix.md)）对照本阶段上游能力做全阶段覆盖核对**，逐项核验上游能力、关键场景、对应 Rust 验收证据以及已登记的延后项与有意偏差，确认无遗漏未分配能力后再签收，并同步更新 [seek-rust-rewrite-plan.md](seek-rust-rewrite-plan.md) 阶段进度表与 [deferred.md](deferred.md) 汇总。
