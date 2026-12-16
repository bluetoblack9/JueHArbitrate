# M2 测试矩阵与事件/CLI 投影覆盖规范

本文档将 [M2 场景清单](m2-scenarios.md)、`tests/event_fixtures.rs` 全部 15 类内部事件与 `arbitrate -p -json` 10 类公开 NDJSON 输出精确映射到 M2.1–M2.5 的责任 crate、测试文件与强制断言，供各批次直接实施与门禁核对。

- 上游场景清单：[docs/m2-scenarios.md](m2-scenarios.md)
- 持久化契约事实源：[docs/m2-state-schema.md](m2-state-schema.md)
- 内部事件基准：`tests/event_fixtures.rs` 与 `tests/fixtures/events/*.jsonl`
- 测试底座：`tests/support/mod.rs`（`TempRoot`、`FsEntry`、`snapshot_tree`、`ScriptedRunner`、`mock_http`）与 `src/bin/mcp-mock.rs`

---

## 表 1：`docs/m2-scenarios.md` `#1`–`#12` 完整场景映射表

> 注：下表“目标测试文件”列为各阶段在对应 crate 或根包下新增/扩展的规划测试文件路径，实际运行以对应批次交付为准。

| 场景编号 | `docs/m2-scenarios.md` 场景摘要 | 目标批次 | 责任 crate | 目标测试文件 | 核心断言与替身要求 |
|---|---|---|---|---|---|
| `#1` | session：新建→首行元数据→流式追加→重启→resume 重物化（含图片/文档资产按名引用） | M2.1（批 A）<br>M2.3（批 C 联动） | `arbitrate-state`<br>（`arbitrate-agent` 联动） | `crates/arbitrate-state/tests/session.rs` | 1. **全生命周期独占锁与 `create()` 同 ID 双场景**：① 两进程争用测试——进程 A 在 `create()` 或 `append_message` 与 `TurnEnd` `save_atomic` 之间持 `<id>.lock` 期间，进程 B 用同一 ID 调用 `create`/`open_for_resume` 立即被 `SessionError::Locked` 拒绝；释放后 `<id>.lock` 文件保留不删除；② 锁内判重与首行原子发布——进程 A `create()` 原子发布完整首行并释放锁后，再用同一 ID 调用 `create()` 必须被 `SessionError::AlreadyExists` 拒绝且原有会话字节不变。<br>2. **`save_atomic` 后句柄不复用**：多轮端到端测试验证 Turn 1 `append_message` → `save_atomic` → Turn 2 `append_message` → 无锁 `read_messages_page` 立即可见 Turn 2 消息 → Turn 2 `save_atomic` → 释放句柄后重启 `load`/`open_for_resume` 完整恢复两轮消息。<br>3. **`open_for_resume` 清理未提交尾段**：截断/未提交尾段原子截断回退至 `committed_message_count`；重物化 `DiskImageRef`/`DiskFileRef`（恢复 `ToolCall.index = None`，不落盘 `ImagePart::url`）。 |
| `#2` | session：continue 取最近更新；-list 输出；no-save 不落盘 | M2.1（批 A 单元）<br>M2.4 / M2.5（批 D 端到端） | `arbitrate-state`<br>`arbitrate`（CLI 根包） | `crates/arbitrate-state/tests/session_nosave.rs`<br>`tests/cli_session_nosave.rs` | 1. `-continue` 精确挑选 `updated_at` 最近会话；`-list` 按约定格式输出会话列表。<br>2. **`--no-save` 无盘验收（三处 `snapshot_tree` 同时对照 + 分支实际执行断言）**：必须同时对 **`$SEEK_HOME`**（覆盖 `projects/<pid>/assets/`、`plans/`、`checkpoints/`、`memory/`、`trusted-projects.json`、`hooks-audit.jsonl`、`opencode-catalog.json`、`skillstats` 与默认 `sessions/`）、**`SEEK_SESSIONS_DIR`**、以及**项目元数据目录 `<canonical_project>/.arbitrate`**（覆盖 `.arbitrate/project-id` 等项目标记）做 `snapshot_tree` 前后对照，并显式区分两类基线职责，防止配置被静默跳过导致的假通过：<br>   - **(a) 初始不存在基线（验证启动与运行零建目录）**：经 `TempRoot::seek_home_uncreated_env()` 与 `TempRoot::seek_sessions_dir_uncreated_env()` 注入（且项目下无 `.arbitrate` 目录），构造含**图片/文档附件引用输入**并启用 **OpenCode 目录刷新**（`Catalogue::refresh` `cache_path = None`）的 Rust 替身；断言 **(i) OpenCode mock HTTP 端确实收到目录刷新请求**（证明刷新分支实际运行），且 **(ii) 运行前后三处 `snapshot_tree` 均为 `None`**（杜绝静默创建任何空目录、项目标记、附件或 `opencode-catalog.json`）。<br>   - **(b) 既有数据 + 已匹配信任授权基线（验证 hooks / MCP / OpenCode 三分支真实执行且零自动写盘）**：经 `TempRoot::seek_home_env()`、`TempRoot::seek_sessions_dir_env()` 与预置 `<canonical_project>/.arbitrate` 预置既有会话 `.jsonl`（含 `--no-save -resume` 未提交残尾）、既有记忆、过期 `opencode-catalog.json`，以及项目级 `hooks.toml` 与 `mcp.json`，**同时在 `trusted-projects.json` 中预置与二者字节 SHA-256 精确匹配的 `"hooks:<canonical_project_path>"` 与 `"mcp:<canonical_project_path>"` 授权记录**；驱动含图片/文档附件引用输入的 `--no-save` 运行，必须同时断言：<br>     1. **Hook 分支确实执行**（例如 `pre_prompt_inject` 注入文本出现在 mock provider 收到的出站请求中，或外部旁路探针观测到执行）；<br>     2. **MCP 分支确实连接并生效**（`mcp-mock` / 连接替身实际收到 `initialize` 与 `tools/list` 请求，且模型工具列表包含发现的 MCP 工具）；<br>     3. **OpenCode 目录刷新分支确实执行**（mock HTTP 端实际收到 catalog 刷新请求）；<br>     4. **三处零落盘**：上述三分支与附件输入全部执行后，运行前后 `$SEEK_HOME`、`SEEK_SESSIONS_DIR`、`<canonical_project>/.arbitrate` 三处 `snapshot_tree` 的目录树、空目录与所有文件原始字节完全一致（`hooks-audit.jsonl` 无追加、`trusted-projects.json` 无重写、`opencode-catalog.json` 字节不变、`assets/` 无新增、`load_committed_prefix_readonly` 告警并越过未提交残尾且零磁盘写入）。 |
| `#3` | memory/soul：写入→decay-GC→重启读取；soul ~500 token 上限（M5 dream 接线） | M2.1（批 A）<br>M2.3（批 C 联动） | `arbitrate-state`<br>（`arbitrate-agent`） | `crates/arbitrate-state/tests/memory_soul.rs` | 1. 验证 `manifest.json`、`memory.jsonl`、`archived.jsonl`、`observe-stats.json` 读写与原子更新；`pinned: true` 免疫 decay-GC，陈旧条目按阈值归档至 `archived.jsonl` 并在重启后精确重读。<br>2. 验证 `soul.md` YAML frontmatter `schema_version: 1`、保留 `## Stable` / `## Pending` 及用户自定义段落、强制执行 ~500 token 上限（M5 dream 生产接线边界预留）。 |
| `#4` | checkpoint：创建/restore/prune；keep-checkpoints 跨 session 保留；undo/redo | M2.1（批 A）<br>M2.2（批 B 注入）<br>M2.4 / M2.5（批 D CLI） | `arbitrate-state`<br>`arbitrate-tools`<br>`arbitrate` | `crates/arbitrate-state/tests/checkpoint.rs`<br>`crates/arbitrate-tools/tests/snapshotter.rs`<br>`tests/cli_checkpoint.rs` | 1. 验证固定目录 `Paths::session_checkpoint_dir(canonical_cwd, sid)` 写入 `checkpoints.jsonl` 与 `checkpoints/index.jsonl`（`ZeroSHA = "0"` 表示不存在，blob 落 `checkpoints/blobs/sha256/<aa>/<bb>/<rest>`）。<br>2. 验证 `ScriptedRunner` 驱动的 Git checkpoint 创建/restore/prune、`keep-checkpoints` 跨 session 保留、以及 File CAS `undo`/`redo` 往返与恢复。 |
| `#5` | plan 快照：transcript 重建（analyze 拒写/approve 执行/resume 重建） | M2.2（批 B 快照与重建）<br>M2.3（批 C Agent 联动）<br>M2.4 / M2.5（批 D CLI `-resume`） | `arbitrate-tools`（`plan::artifact` 与 `reconstruct_from_transcript`）<br>`arbitrate-agent`<br>`arbitrate` | `crates/arbitrate-tools/tests/plan_snapshot.rs`<br>`crates/arbitrate-agent/tests/plan_mode.rs`<br>`tests/cli_plan_resume.rs` | 1. **格式与写入归属清晰**：快照格式由 `docs/m2-state-schema.md` §8 定义（路径由 `arbitrate-core::paths::Paths::project_plans` 提供），原子写入与纯函数重建归 **M2.2 `arbitrate-tools::plan`**——验证 `<root>/projects/<pid>/plans/<slug>.md` 含 `schema_version: 1`、`session_id`、`created_at`、`source: "propose"`、slug 截断/冲突后缀与损坏/孤儿 transcript 容错重建。<br>2. **Agent 联动验收**（M2.3，Plan 6）。验证分析态拒绝写与破坏性工具，批准后进入执行态，调整后相同步骤可重新审批。状态应用前取消时状态不变，应用后正常取消收尾保留原 tool 结果并按保存策略提交。<br>3. **CLI 恢复验收**（M2.4 / M2.5，Plan 7）。篡改或删除快照 Markdown 后仍从已提交 transcript 重建。旧批准后的已提交末批含尚未完成的其它调用时，已配对的调整、取消和损坏批准在修复、保存及第二次恢复后仍得到相同工作流、步骤和游标。未提交尾段对照不参与重放，无盘恢复不写会话文件。 |
| `#6` | 损坏输入：截断 JSONL、未知 schema 版本、非法首行 → 明确报错不静默置空 | M2.1（批 A） | `arbitrate-state` | `crates/arbitrate-state/tests/corruption.rs` | 1. 逐项覆盖 §2.6 四入口（`load` / `load_committed_prefix_readonly` / `open_for_resume` / `read_messages_page`）对非法首行、未知 `schema_version`、`committed_message_count` 越界、已提交前缀坏行、未提交尾段完整行/截断半行的差异化契约。<br>2. 覆盖 `memory.jsonl` 超 `4 MiB` 单行上限与非法 JSON/未知版本、`soul.md` 未知 `schema_version`、`.stats.jsonl` 坏行计入损坏计数、`trusted-projects.json` 损坏降级为空集合并告警（绝不隐式信任）。 |
| `#7` | 资产：缺失引用报错；名穿越（../、分隔符）拒绝；32MiB 上限；原子写失败恢复 | M2.1（批 A） | `arbitrate-state` | `crates/arbitrate-state/tests/assets.rs` | 1. 缺失本地资产引用明确报错（与消息发送层 `resolve_images`/`resolve_files` never-error 降级区隔清楚）。<br>2. 资产名含 `..`、`/`、`\` 等路径穿越字符一律拒绝。<br>3. 图片超 `32 MiB` / 文档超 `100 MiB` 上限拒绝写入；模拟原子写 `rename`/临时文件失败时原资产与目录保持一致且清理 `.tmp`。 |
| `#8` | 项目标识：规范化路径稳定、项目隔离、无旧哈希兼容 | M2.1（批 A） | `arbitrate-state`<br>（协同 `arbitrate-core`） | `crates/arbitrate-state/tests/project_identity.rs` | 1. 经 `canonical_project_root`（含 symlink、`..`、Windows `\\?\` 剥离）验证 `project_id` 跨别名稳定性与不同项目隔离性。<br>2. 验证 `.arbitrate/project-id` 精确格式 `16 hex + "\n"`、无 `~/.seek`/`.seek` 旧哈希兼容。<br>3. 验证 §7 项目移动矩阵：记忆随 `.arbitrate/project-id` 移动并更新 `manifest.json.abs_path`；`assets`/`plans`/`checkpoints`/`subagents_index` 与 `hooks`/`mcp` 信任记录锚定新路径哈希并强制重新信任。 |
| `#9` | 权限：双轴全组合矩阵；拒绝即工具结果；子代理收紧（M4） | M2.2（批 B） | `arbitrate-tools` | `crates/arbitrate-tools/tests/permission.rs` | 1. 覆盖 **`Preference(Deny / Ask / Yolo) × Workflow(None / PlanAnalyze / PlanExecute)`** 双轴正交全组合矩阵（Workflow 冲突时恒优先于 Preference），覆盖 7 类 `Kind`（`bash`/`write`/`edit`/`read`/`memory_remember`/`skill_install`/`git`）与 `ApprovalCallback`（`AllowOnce` / `AllowKindForSession` / `Deny`）。<br>2. 断言权限拒绝映射为正常工具结果（`ToolExecEnd { err: null, result: "...permission denied..." }`，与 `tests/event_fixtures.rs` 一致）而非中止代理循环。<br>3. 验证 `PlanAnalyze` 拒写且被拒 `bash`/`git` 子进程零启动（`ScriptedRunner::assert_zero_calls`）、单缓冲区信任门控（`trusted-projects.json` + `hooks-audit.jsonl`）；M4 子代理 `tighten` 收紧契约入口预留。 |
| `#10` | 工具：24 静态工具注册裁剪；-tools 白名单未知名 exit 2；MCP schema 冻结 | M2.2（批 B）<br>M2.4 / M2.5（批 D CLI） | `arbitrate-tools`<br>`arbitrate`（CLI） | `crates/arbitrate-tools/tests/registry_mcp.rs`<br>`tests/cli_tools_whitelist.rs` | 1. 验证 24 个静态内建工具注册与按模型/模式（如 plan/`--no-save`）裁剪后的确定性 `Vec<ToolSpec>` 顺序。<br>2. CLI `-tools` 传入未知工具名（并逐一覆盖 M4 四保留名 `agent`/`enter_worktree`/`exit_worktree`/`schedule_wakeup`）时向 stderr 输出明确错误并返回 **exit 2**。<br>3. **`mcpconfig` 解析与三层提示优先级**：在 Rust 临时目录新建 `mcp.json`，验证外部 JSON 键 `"mcpServers"`、可选 `"mcp_prompt"`、`"prefix": false` 与可选 `"hint"` 解析，以及 `mcptool::prompt_section` 三层优先级（**用户 `hint` 原文优先覆盖内置 `knownServers` [如 `semble`]，再回退通用工具清单**）。<br>4. **`mcptool` `NoPrefix` M4 四保留名守卫**：当 `prefix = false` 时，MCP 宣告 `agent`/`enter_worktree`/`exit_worktree`/`schedule_wakeup` 或已注册重名均强制回退 `<server>__<tool>`，绝不占用裸名。<br>5. **`mcp-mock` 乱序与分发测试**：使用 `src/bin/mcp-mock.rs` 验证 `tools/list` 不同顺序脚本仍产出确定性排序与跨启动字节一致的冻结 schema、`match_tool` 按名分发及坏 JSON `-32700` 恢复。 |
| `#11` | distill 基础能力：mock provider 提炼→写入→重启读取 | M2.3（批 C） | `arbitrate-agent`<br>（依赖 `arbitrate-state`） | `crates/arbitrate-agent/tests/distill.rs` | 1. 使用 `mock_http` 替身驱动 distill / observe 管线从历史对话提炼候选记忆并写入 `memory.jsonl` 与 `observe-stats.json`。<br>2. 释放上下文后重启重新读取 `memory.jsonl`，断言提炼结果、元数据与统计计数完整保留。 |
| `#12` | -install：Windows PATH 幂等/错误、非 Windows 拒绝、无 key 短路（pathop 替身） | M2.4 / M2.5（批 D） | `arbitrate`（CLI）<br>（依赖 `arbitrate-core::pathop`） | `tests/cli_install.rs` | 1. 在无任何 API key 环境变量下执行 `-install` 短路进入安装逻辑（不触发 provider 初始化报错）。<br>2. 非 Windows 平台返回明确拒绝信息（`install: adding ... to PATH is only supported on Windows`）并退出码 `1`。<br>3. Windows 逻辑经 `arbitrate_core::pathop::WindowsBackend` 内存替身验证重复执行幂等、已写注册表但进程 PATH 失败的 `PathopError::ProcessPathUpdate` 部分成功恢复、以及后端拒绝报错（不改动真实注册表或 PATH）。 |

---

### 表 1 补充 · Plan 5 工具层实测

| 场景 | 已执行用例 | 断言与平台范围 |
| --- | --- | --- |
| `#4` | `snapshotter.rs` 的 `nested_write_and_existing_edit_record_complete_cas_and_survive_reopen`、`cas_finalisation_failure_reports_file_written_and_preserves_pending_record`、`refused_exclusive_create_cancels_capture_and_allows_retry` | 重开后可撤销和重做。写入后终结失败保留待定记录，确认创建被拒后撤销捕获并可重试。最后一项仅适用于 Unix 非特权用户。 |
| `#9` | `permission.rs` 的 `workflow_matrix_plan_analyze_and_plan_execute_pre_approved`、`git_tool.rs` 的 `remote_query_requires_execution_workflow_and_cancel_prevents_spawn`、`shell_jobs.rs` 的 `analyze_uses_only_direct_lookup_and_deny_or_cancel_launches_nothing` | 核对工作流限制、Git 受控派发及 Bash 拒绝或取消时零启动。最后一项仅在 Unix 运行。 |

以上用例在本机 macOS arm64 通过。[代码评审记录](reviews/m2-plan5-tools-mcp-code-review.md)列出实现基线和验证命令，[交付归档](archive/m2-plan5-tools-mcp/README.md)记录三平台原生结果。

## 表 2：15 类内部事件（`tests/event_fixtures.rs`）全量覆盖映射表

`tests/event_fixtures.rs` 冻结了全部 15 类内部事件 `KINDS`。既有 4 份 M0 fixture（`tests/fixtures/events/{plain-text,tool-call,permission-denied,plan}.jsonl`）共覆盖 **11 类**事件；缺失的 **4 类**事件（`ToolDelta`、`ErrorEvent`、`PlanProposalAdjustRequested`、`PlanProposalCancelled`）必须在 **M2.3（批 C，`arbitrate-agent`）** 显式补充测试，并在测试中**断言 M0 fixture 与批 C 新增测试的合并覆盖集合严格等于 `tests/event_fixtures.rs` 的全部 15 类 `KINDS`**。

| 序号 | 内部事件 `kind`（严格匹配 `KINDS`） | `tests/event_fixtures.rs` `required_fields` | M0 Fixture 覆盖情况 | 批 C（`arbitrate-agent`）补充测试与核心断言 |
|---|---|---|---|---|
| 1 | `AgentStart` | `[]` | 已覆盖（4 份全含） | `arbitrate-agent` 循环启动首事件断言 |
| 2 | `AgentEnd` | `[]` | 已覆盖（4 份全含，含 `turns`, `tool_calls`） | `arbitrate-agent` 循环结束尾事件断言 |
| 3 | `TurnStart` | `["index"]` | 已覆盖（4 份全含） | 多轮驱动验证 `index` 递增 |
| 4 | `TurnEnd` | `["index"]` | 已覆盖（`plain-text`/`tool-call`/`permission-denied`） | 每轮结束触发提交边界并携带 `index` |
| 5 | `MessageStart` | `[]` | 已覆盖（`plain-text`） | 流式消息开始事件断言 |
| 6 | `MessageDelta` | `["delta", "reasoning"]` | 已覆盖（`plain-text`、`tool-call`） | 分别覆盖 `reasoning: false`（正文）与 `reasoning: true`（推理） |
| 7 | `MessageEnd` | `[]` | 已覆盖（`plain-text`/`tool-call`/`permission-denied`） | 携带或不携带 `has_tool_calls` 结束标记 |
| 8 | `ToolExecStart` | `["call_id", "name"]` | 已覆盖（`tool-call`/`permission-denied`/`plan`） | 工具执行开始，含 `call_id`、`name`、`args` |
| 9 | `ToolDelta` | `[]` | **M0 未覆盖（缺失 1/4）** | **批 C 必补（`crates/arbitrate-agent/tests/events_coverage.rs`）**：驱动实现 `StreamingTool` 的 `think` 工具，断言在 `ToolExecStart` 与 `ToolExecEnd` 之间发射增量 `ToolDelta` 事件 |
| 10 | `ToolExecEnd` | `["call_id", "name"]` | 已覆盖（`tool-call`/`permission-denied`/`plan`） | 正常结果与权限拒绝均保持 `err: null`（`permission denied` 写入 `result`） |
| 11 | `ErrorEvent` | `[]` | **M0 未覆盖（缺失 2/4）** | **批 C 必补（`crates/arbitrate-agent/tests/events_coverage.rs`）**：驱动流中断、未确认孤儿 `tool_calls` 或 `finish_reason == "length"` 截断场景，断言发射 `ErrorEvent`（且孤儿 `tool_calls` 不提交历史） |
| 12 | `PlanProposalApproved` | `["steps"]` | 已覆盖（`plan.jsonl`） | `AskUserCallback` 批准后发射并进入执行 |
| 13 | `PlanProposalAdjustRequested` | `[]` | **M0 未覆盖（缺失 3/4）** | **批 C 必补（`crates/arbitrate-agent/tests/events_coverage.rs`）**：注入 `AskUserCallback` 返回 `adjust`（附调整意见），断言发射 `PlanProposalAdjustRequested` 且保持 `PlanAnalyze` |
| 14 | `PlanProposalCancelled` | `[]` | **M0 未覆盖（缺失 4/4）** | **批 C 必补（`crates/arbitrate-agent/tests/events_coverage.rs`）**：注入 `AskUserCallback` 返回 `cancel`，断言发射 `PlanProposalCancelled`、清空计划审批状态并退出 `PlanAnalyze` |
| 15 | `PlanStepUpdated` | `["steps", "current_idx"]` | 已覆盖（`plan.jsonl`） | 步骤推进与状态迁移断言 |

- **全量覆盖门禁断言**：批 C 测试套件须读取 `tests/fixtures/events/*.jsonl` 收集的 11 类事件，与批 C 运行时捕获的事件 `BTreeSet` 求并集，显式 `assert_eq!` 该并集严格等于 `tests/event_fixtures.rs` 中定义的全部 15 类 `KINDS`（不多不少）。

---

## 表 3：10 类 CLI 公开 NDJSON 投影映射表（`arbitrate -p -json`）

经对照上游 `cmd/seek/main.go:2751-2900`（`jsonLine`、`runJSON`）与 `cmd/seek/json_test.go:1-336` 核对，M2.0 草案中的 `call_id`/`err`/`message` 属于早期占位名，上游锁定线格式为统一扁平 `JsonLine` 结构体，采用 Go `omitempty` 语义（空字符串、`0`、`false` 省略序列化）：

| # | `type` | 映射内部 `Event` | 实际输出字段（严格省略空串 / `0` / `false`） | 上游测试锚点 |
| --- | --- | --- | --- | --- |
| 1 | `agent_start` | 调用前合成一次，消费 `Event::AgentStart` 去重 | `type`, `model?`（仅本事件携带 `model`；空串省略） | `TestRunJSON_AgentStartCarriesModel`, `TestRunJSON_ModelOmittedWhenEmpty` |
| 2 | `turn_start` | `Event::TurnStart` | `type`, `index?`（`0` 省略，与 Go `omitempty` 一致） | `TestRunJSON_PlainTextTurn` |
| 3 | `text_delta` | `Event::MessageDelta { reasoning: false }` | `type`, `delta?` | `TestRunJSON_PlainTextTurn` |
| 4 | `reasoning_delta` | `Event::MessageDelta { reasoning: true }` | `type`, `delta?` | `TestRunJSON_ReasoningDelta` |
| 5 | `tool_start` | `Event::ToolExecStart` | `type`, `id?`, `name?`, `args?`（字段名为 `id`，非 `call_id`） | `TestRunJSON_ToolCallSuccess` |
| 6 | `tool_delta` | `Event::ToolDelta` | `type`, `id?`, `name?`, `delta?`, `reasoning?`（`false` 省略） | `runJSON` 的 `ToolDelta` 分支，Rust 补测流式分块 |
| 7 | `tool_end` | `Event::ToolExecEnd` | `type`, `id?`, `name?` + 互斥分支：`err.is_some()` 时仅输出 `error`（省略 `result`/`bytes`）；`err.is_none()` 时输出 `result?`（空省略）与 `bytes?`（`result.len()`，`0` 省略）。权限拒绝在 `Event::ToolExecEnd` 中 `err == None`，故走 `result`+`bytes` 分支 | `TestRunJSON_ToolCallSuccess`, `TestRunJSON_ToolCallError` |
| 8 | `turn_end` | `Event::TurnEnd` | `type`, `index?`, `prompt_tokens?`, `completion_tokens?`, `cache_hit_tokens?`, `tool_calls?` | `TestRunJSON_PlainTextTurn`, `TestRunJSON_ToolCallSuccess` |
| 9 | `agent_end` | `Event::AgentEnd` | `type`, `turns?`, `tool_calls?`, `prompt_tokens?`, `completion_tokens?`, `cache_hit_tokens?`, `session_id?`（`--no-save` 或无会话时省略 `session_id`） | `TestRunJSON_PlainTextTurn`, `TestRunJSON_AgentEndHasCumulativeTokens`，Rust 补测无盘省略 |
| 10 | `error` | `Event::ErrorEvent` / 运行期致命错误 | `type`, `error?`（字段名为 `error`，非 `message`）；若运行返回错误且未曾从事件流发出 `error` 行，兜底补发一条并置非零退出码 | `TestRunJSON_ErrorEvent` |

Rust 验收见 `tests/cli_json_ndjson.rs` 和 `src/cli/json_out.rs`。进入 JSON 运行阶段先发一条 `agent_start`，每行以 LF 结尾并立即刷新。工具结果按 UTF-8 字节计数。`turn_end` 用本轮用量，`agent_end` 用本次轮数、工具调用数和含恢复基线的累计用量。

启动及参数错误不进入事件流。运行阶段首个 `ErrorEvent`、提交提示失败或缺失终态时只发一条 `error` 并以 1 退出。即使截断后内部继续提交，也不再投影成功终行或预测。输出失败时取消并排空内部事件，诊断仅写 stderr。

### 投影隐藏与流/退出码隔离规则

1. **隐藏不发射事件**：以下 6 类内部事件**不得**作为独立 CLI stdout NDJSON 行发射：
   - `MessageStart`
   - `MessageEnd`
   - `PlanProposalApproved`
   - `PlanProposalAdjustRequested`
   - `PlanProposalCancelled`
   - `PlanStepUpdated`
   （`MessageDelta { delta, reasoning }` 固定按 `reasoning` 布尔值拆分为 `text_delta` 或 `reasoning_delta`；计划审批与步骤更新通过内部工具结果与状态持久化体现，不产生独立 stdout 行。）
2. **stdout / stderr 严格隔离**：
   - `stdout` 仅允许逐行输出合法的上述 10 类 NDJSON 对象，严禁混入日志、banner、进度提示或恢复告警。
   - 所有诊断日志、`load_committed_prefix_readonly` / `open_for_resume` 告警与 CLI 报错详情**仅输出到 `stderr`**。
3. **非零退出码语义**：
   - 发生致命错误或 `ErrorEvent` 导致运行失败时：向 `stdout` 发射 `{"type":"error", ...}`，向 `stderr` 输出诊断文本，并返回非零退出码（运行时错误返回 `1`；参数/工具白名单错误如未知 `-tools` 返回 `2`）。

---

## M2 全阶段覆盖核对与签收汇总

2026-12-16，M2 全部 7 份子执行计划（覆盖 M2.0–M2.5）均已通过代码评审、本地全量门禁与 Linux / macOS / Windows 三平台原生 CI 并以 merge commit 合入 `main`（收口提交 `db266c2f91a3490023afacf9eb2b8e16ac2275ea`，最终工作区实测 1,307 项主测试通过、0 失败、6 项按配置忽略）。

### 1. 子计划签收总表（Plan 1–Plan 7）

| 执行计划 | 逻辑子阶段 | PR & 合并 SHA（`main`） | 冻结实现 SHA | 三平台原生 CI（最终实现） | 行为覆盖记录与交付归档 |
| --- | --- | --- | --- | --- | --- |
| **Plan 1** | M2.0 前置契约与测试底座 | PR #10 · `8c25b9b` | `63c5cf9` | Push `47040879728` / PR `47040885708` | [Plan 1 归档](archive/m2-foundation-contracts/README.md) · [m2-state-schema.md](m2-state-schema.md) |
| **Plan 2** | M2.1（上）`assets`/`session`/`sessionexport` | PR #12 · `6420715` | `1abbd12` | Push `47128287984` | [Plan 2 覆盖记录](superpowers/plans/2026-12-03-m2-plan2-session-assets.md) · [归档](archive/m2-plan2-session-assets/README.md) |
| **Plan 3** | M2.1（下）`memory`/`checkpoint`/`skill*` | PR #13 · `90e51ac` | `dc9409d` | Push `47740612063` | [Plan 3 覆盖记录](superpowers/plans/2026-12-03-m2-plan3-memory-checkpoint-skill.md#行为覆盖记录上游测试与设计锚点--rust-验收用例) · [归档](archive/m2-plan3-memory-checkpoint-skill/README.md) |
| **Plan 4** | M2.2（上）B1 权限/沙箱/LSP/bgjob 底座 | PR #15 · `efbdf41` | `bbe6800` | Push `48517879161` | [Plan 4 覆盖记录](superpowers/plans/2026-12-07-m2-plan4-tools-foundation.md#行为覆盖记录上游测试与设计锚点--rust-验收用例) · [归档](archive/m2-plan4-tools-foundation/README.md) |
| **Plan 5** | M2.2（下）B2 24 工具 + B3 MCP 桥 | PR #16 · `d5add6f` | `ffb6178` | Push `48989047028` / PR `48989052198` | [Plan 5 覆盖记录](superpowers/plans/2026-12-10-m2-plan5-tools-mcp.md#plan-5-实施覆盖) · [评审](reviews/m2-plan5-tools-mcp-code-review.md) · [归档](archive/m2-plan5-tools-mcp/README.md) |
| **Plan 6** | M2.3 批 C `arbitrate-agent` 全量 | PR #17 · `92c167e` | `3fbfacf` | Push `49243430316` | [Plan 6 覆盖记录](superpowers/plans/2026-12-12-m2-plan6-agent.md#plan-6-实施覆盖) · [评审](reviews/m2-plan6-agent-code-review.md) · [归档](archive/m2-plan6-agent/README.md) |
| **Plan 7** | M2.4 + M2.5 Headless CLI 与阶段验收 | PR #18 · `db266c2` | `8e458e3` | Push `49749303032` / PR `49749313867`（归档 `538401d`：`49768319697` / `49768328677`） | [Plan 7 覆盖记录](superpowers/plans/2026-12-14-m2-plan7-cli-acceptance.md#实施覆盖记录) · [评审](reviews/m2-plan7-cli-acceptance-code-review.md) · [归档](archive/m2-plan7-cli-acceptance/README.md) |

### 2. 上游能力、场景与门禁全阶段覆盖核对

| 核对维度 | 上游能力 / 规格范围（`cb27b90d`） | 实际 Rust 验收落点 | 核对结论 |
| --- | --- | --- | --- |
| **M2 场景 `#1`–`#12`** | [m2-scenarios.md](m2-scenarios.md) 全部 12 类存储、重启、无盘、损坏、资产、身份、权限、工具、提炼与 `-install` 场景 | `crates/arbitrate-state/tests/{session,session_nosave,memory_soul,checkpoint,corruption,corruption_state,assets,project_identity,skill_and_mgr}.rs`、`crates/arbitrate-tools/tests/{snapshotter,plan_snapshot,permission,registry_mcp}.rs`、`crates/arbitrate-agent/tests/{plan_mode,distill,session_runtime,turn_commit,approval}.rs`、`tests/{cli_session_nosave,cli_checkpoint,cli_plan_resume,cli_tools_whitelist,cli_install,cli_saved_assets,m2_acceptance}.rs` | **12/12 全部覆盖并通过三平台 CI** |
| **表 2 · 15 类内部事件** | `tests/event_fixtures.rs` 冻结的 15 类 `KINDS`（M0 既有 11 类 + M2.3 补齐 4 类） | `tests/event_fixtures.rs` + `crates/arbitrate-agent/tests/events_coverage.rs`（含并集 `== KINDS` 严格断言） | **15/15 全集覆盖并通过** |
| **表 3 · 10 类公开 NDJSON** | `arbitrate -p -json` 扁平 `JsonLine` 10 类投影、6 类隐藏事件与 stdout/stderr/退出码隔离 | `src/cli/json_out.rs` + `tests/cli_json_ndjson.rs` | **10/10 全集覆盖并通过** |
| **状态组与导出（12 包）** | `assets`/`session`/`sessionexport`/`memory`（存储与 soul）/`checkpoint`/`skill`/`skillmgr`/`skillstats` | `crates/arbitrate-state/`、`crates/arbitrate-surfaces/src/sessionexport.rs`、`crates/arbitrate-surfaces/tests/sessionexport.rs`（`memory/{hook,distill}` 归 `arbitrate-agent`，`memory/dream` 归 M5） | **已全量核对并签收** |
| **工具底座与 24+MCP 工具（9+20）** | `permission`/`askuser`/`sandbox`/`bgjob`/`fsobserve`/`lspclient`/`registry`/`repeatguard` + 24 静态工具 + `mcpconfig`/`mcp`/`mcptool` | `crates/arbitrate-tools/tests/{permission,ask_user,registry_repeatguard,sandbox_trampoline,bgjob,fsobserve,lspclient,file_reads,file_writes,shell_jobs,git_tool,webfetch,deepseek_tools,plan_mode_tools,plan_snapshot,references_tool,skill_tool,skill_install_tools,memory_tools,mcpconfig,mcp_client,registry_mcp,registry_tools}.rs`、`tests/{mcp_client_stdio,sandbox_trampoline}.rs`（M4 四保留名显式拦截） | **已全量核对并签收** |
| **Agent 循环与编排（8 包）** | `hooksconfig`/`hooks`/`sysprompt`/`suggester`/`fileroute`/`memory_hook`/`distill`/`agent`/`friction` | `crates/arbitrate-agent/tests/{hooksconfig,hooks,sysprompt,suggester,fileroute,memory_hook,distill,agent,turn_stream,turn_commit,dispatch,retry_budget,summarise,translate,attachments,approval,plan_mode,friction,session_runtime,events_coverage}.rs`、`tests/agent_session_mcp.rs` | **已全量核对并签收** |
| **Headless CLI 与 7 子命令** | 32 顶层 flag、12 预分发动词、3 位置车道、7 条 provider 路由、`-install`、`setup`/`vision`/`trust`、`session`/`memory`/`checkpoint`/`undo`/`redo`/`skill`/`hooks` 及 M3/M4/M5 stub | `src/cli/**`、`tests/{cli_contract,cli_scaffold,cli_providers,cli_json_ndjson,cli_session_nosave,cli_plan_resume,cli_saved_assets,cli_checkpoint,cli_skill,cli_subcommands,cli_tools_whitelist,cli_install,m2_headless,m2_acceptance}.rs` | **已全量核对并签收** |
| **架构与发布红线** | 零 Go 依赖、旧数据隔离、冻结资产原字节、纯层零网络/UI 依赖图、`cargo-deny`、Linux musl 静态二进制无 `PT_INTERP`/无 `DT_NEEDED` 与 `-version` 冒烟 | `tests/{assets,asset_checkout,dependency_graph,fixture_manifest,workspace_meta}.rs` + Linux `ubuntu-latest` CI（Run `49749303032` / `49768319697`） | **全部通过** |

### 3. 遗漏排查、已批准偏差与延后归属

- **未分配上游能力核查**：零遗漏。M2 范围外能力均已明确归属至 M3（TUI / `clipimage` / `skilldistill` / `upgrade` / Windows 交互 PATH 提示）、M4（`subagent` / `worktree` / `goal` / `autopilot` / `routines` 及 4 个保留工具）、M5（`rpc` / `acp` / `controlplane` / `serve` / `keys` / `-dream` / `-benchmark` / 语音前端 / 冻结前端契约适配）或 M6（评测 / 在线缓存正对照 / 正式发布与存量上游样例清理）。
- **已批准偏差总表**：安全强化、分层解耦与 Rust 原生持久化偏差统一登记于 [plans/m2-headless-agent.md §4](plans/m2-headless-agent.md) 与 [DECISIONS.md](DECISIONS.md)（`D01`–`D20`）。
- **延后与手工在线门控**：M2 已关闭项、移交后续阶段清单及全部 9 项「未运行（未验证）」手工在线门控（含 M2 `tests/m2_acceptance.rs::live_deepseek_smoke`）统一收口于 [deferred.md](deferred.md#延后登记m25-末)。
