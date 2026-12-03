# ARCHITECTURE.md — 架构地图与文档路由

> **定位**：按任务查阅的稳定架构与文档路由索引，提供 crate 职责、阶段依赖边界、跨层 trait 指针与专项文档入口；实时阶段进度与当前开工入口统一以 [MIGRATION.md](MIGRATION.md) 为单一事实源。本文**不替代**锁定上游 Go 源码（[UPSTREAM-REFERENCE.txt](../UPSTREAM-REFERENCE.txt)）的行为核对与各专项契约文档。

## 1. Workspace Crate 职责与阶段边界（9 Package）

- **权威依赖方向与门禁**：完整依赖方向见 [总纲 · Crate 布局与依赖方向](seek-rust-rewrite-plan.md#crate-布局与依赖方向)，机器强制允许表与外部传递依赖黑名单见 [tests/dependency_graph.rs](../tests/dependency_graph.rs)（同时校验默认与 `--all-features`，禁止 `arbitrate-core` / `arbitrate-state` 直接或传递引入 `reqwest`/`hyper`/`rustls`/`tokio`/`ratatui`/`crossterm`/`landlock`，且 workspace 禁开 `serde_json/preserve_order`）。

| Package | 职责 | 目标依赖方向（阶段区分） | 归属阶段 |
| --- | --- | --- | --- |
| `arbitrate-core` | 无网络、无 UI 叶子层（paths / config / types / pricing / cache / childenv / pathop / diff / frontmatter / imgrefs / filerefs / keymap / i18n / projectmd / agenttypes） | 零本地依赖 | M0（M2.0 补路径 helper） |
| `arbitrate-deepseek` | DeepSeek 一等客户端（chat / stream / retry / files / fim / search / vision / asr / tts / resolve） | 仅依赖 `core`（**禁依赖 `llm`**） | M1（M2.0 补 `OwnedFileResolver`） |
| `arbitrate-llm` | 通用 Provider 层（Anthropic / OpenAI / Gemini / Compatible / OpenCatalog） | 仅依赖 `core`（**禁依赖 `deepseek`**） | M1（M2.0 补无密钥/默认认证头隔离） |
| `arbitrate-state` | 持久化状态与领域操作（assets / session / memory / soul / checkpoint / skill） | **仅依赖 `core`**（零网络、零 provider、零 UI） | M2.0 契约 + M2.1（Plan 2/3） |
| `arbitrate-tools` | 权限/提问策略、沙箱/后台作业/观测/LSP 底座、24 静态工具、MCP 桥；M4 补 worktree/routines | 仅依赖 `core`、`state`、`deepseek`（禁依赖 `llm`/`agent`/`tui`/`surfaces`） | M2.0 契约 + M2.2（Plan 4/5）+ M4 |
| `arbitrate-agent` | 双车道 Agent 循环、hooks/trust/audit、sysprompt、suggester、fileroute、memory_hook/distill、friction；M4 补编排 | 依赖 `core`、`state`、`tools`、`deepseek`、`llm` | M2.3（Plan 6）+ M4 |
| `arbitrate-surfaces` | M2：`sessionexport`；M5：`rpc`、`acp`、`controlplane(serve)` | **M2.1 `sessionexport` 仅依赖 `core`、`state`**；M5 接入 `agent` 及其下层（禁依赖 `tui`） | M2.1（Plan 2 `sessionexport`）+ M5 |
| `arbitrate-tui` | `ratatui` + `crossterm` 交互终端 UI | 依赖 `agent` 及其下层（禁依赖 `surfaces`） | M3 |
| `arbitrate`（根 bin） | 产品 CLI 入口 `src/main.rs` 与测试辅助 `src/bin/mcp-mock.rs` | 装配各层 | M0 脚手架 + M2.4（Plan 7）+ M3–M5 |

## 2. 跨层解耦边界（防循环依赖）

| 边界 | 定义位置 | 消费者 / 注入方 |
| --- | --- | --- |
| Checkpoint 变更分类 | `arbitrate-state::checkpoint::{ChangeKind, ActionSummary}` | `arbitrate-tools::callbacks::Snapshotter` / 上层桥接 |
| Skill 远程抓取 | `arbitrate-state::skillmgr::{TarballFetcher, GitFetcher}` | 上层注入 `reqwest` / `git`，保持 `state` 零网络依赖 |
| Provider 无关工具定义 | `arbitrate-tools::callbacks::ToolSpec` | `arbitrate-agent` 分别投影至 `deepseek` 与 `llm` |
| UI 审批 / 提问 / 记账 | `arbitrate-tools::callbacks::{ApprovalCallback, AskUserCallback, CostSink}` | M2 测试、M3 TUI、M5 surfaces 注入 |
| 子代理派生占位 | `arbitrate-tools::spawner::AgentSpawner` | M2 仅定义 trait；M4 `arbitrate-agent` 注入实现 |
| 拥有式文档解析器 | `arbitrate-deepseek::OwnedFileResolver` | 长生命周期 `AgentConfig`（`Send + Sync + 'static`） |

## 3. 文档与上游设计按需查阅路由

- **规则与流程**（始终遵守）：[AGENTS.md](../AGENTS.md)
- **索引与实时状态**（按任务查阅）：本文 [ARCHITECTURE.md](ARCHITECTURE.md)、[DECISIONS.md](DECISIONS.md)、[MIGRATION.md](MIGRATION.md)（**实时进度与当前入口唯一维护点**）
- **总纲与阶段规划**：[seek-rust-rewrite-plan.md](seek-rust-rewrite-plan.md)、[plans/](plans/)
- **上游设计参照（只读）**：锁定提交与本地路径见 [UPSTREAM-REFERENCE.txt](../UPSTREAM-REFERENCE.txt)（其 `local_reference` 下的 `docs/guide-architecture.md` 与 `docs/prd/` 为原始设计依据）
- **专项契约与测试矩阵**：
  - 存储 Schema / 锁 / `--no-save`：[m2-state-schema.md](m2-state-schema.md)
  - 场景、15 内部事件与 10 NDJSON 矩阵：[m2-test-matrix.md](m2-test-matrix.md)、[m2-scenarios.md](m2-scenarios.md)
  - CLI 语法 / 退出码 / 子命令审计：[cli-source-audit.md](cli-source-audit.md)
  - M1 Provider 契约与偏差总表：[m1-provider-contract.md](m1-provider-contract.md)
  - 延后边界与手工门控：[deferred.md](deferred.md)
- **历史审计留档**（默认不读入常规上下文，追溯提交/CI 时查阅）：[archive/](archive/) 与已合入的 [superpowers/plans/](superpowers/plans/)。
