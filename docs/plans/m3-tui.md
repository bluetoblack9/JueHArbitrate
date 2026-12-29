# M3 — TUI（`arbitrate-tui`）+ `clipimage` + `skilldistill` + `upgrade`（详细拆分）

> M3 阶段拆分 **r3**（2026-12-16）。本文定义技术 Spike、五份执行计划的范围与依赖、跨层契约、偏差及验收条件。实时进度与当前入口见 [MIGRATION.md](../MIGRATION.md)。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约见其 Global Constraints 1–14，本文隐含包含）· 前置参考：[m0-scaffold-core.md](m0-scaffold-core.md) · [m1-providers.md](m1-providers.md) · [m2-headless-agent.md](m2-headless-agent.md)。
> 源码参照：上游 commit `cb27b90d2979f5f840526100b28ade586d034df9`（`v0.12.0-5-gcb27b90`，与 [UPSTREAM-REFERENCE.txt](../../UPSTREAM-REFERENCE.txt) 一致），只读；不编译、不运行 Go 代码，不执行 `teatest` 或采集 Go 渲染输出，不兼容旧 Go 项目文件与记录。
> 基线说明：M0（`527ec07`）、M1（PR #9 `a9cb906`）、M2（PR #10/#12/#13/#15/#16/#17/#18 与收口 PR #19 `614dc11`）均已三平台原生 CI 签收；现有能力以 `main @ 614dc11` 为基线。§3.3 中的新增接口由对应执行计划细化。
> 本次修订统一了会话分叉、`--no-save`、手动与自动技能提炼的边界。上游依据与复核结论见文末。

---

## 1. 阶段概述

**目标**：交付完整交互式终端 TUI（`arbitrate-tui`）、剪贴板图片抓取（`clipimage`）、手动与自动技能提炼（`arbitrate-agent::skilldistill`）、基于独立发布渠道 `RELEASE-CHANNEL.json` 的自升级系统（`src/upgrade/` + CLI `-upgrade*` + TUI `/upgrade` 与 24h 检查缓存）、`skill drafts show` 相似度差异接线、`keymap` 交互键位映射渲染，以及 Windows 首次交互启动 PATH 提示（含 `pathop` UNC 与 Unicode 比较收口）。

**上游实测规模**（基于锁定 commit `cb27b90d` 静态清点）：

| 组 | 上游路径 | 实测源码行（Go） | 实测测试行（Go） | M3 有效范围与 Rust 归属 |
|---|---|---|---|---|
| 交互式 TUI | `internal/tui/`（26 源码 / 36 测试，含 `teatest` 253 行） | 10,743 | 12,832 | 全量归 `crates/arbitrate-tui/`；`/goal`、`/agents`、`/worktrees`、cron/subagent 状态栏徽章、`SubagentWake` 与 webhook 通知保留显式 trait 占位（M4 注入） |
| 技能提炼 | `internal/skilldistill/`（`skilldistill.go` 842 + `auto.go` 558） | 1,400 | 1,349 | 归 `crates/arbitrate-agent/src/skilldistill/`（保持 `arbitrate-state` 零网络/零 provider）；`nearest_skill` 同步供给 `src/cli/subcommands/skill.rs` |
| 自升级系统 | `internal/upgrade/`（9 源码 / 3 测试，含 `checkcache.go`） | 1,079 | 883 | 归根包 `src/upgrade/` + 仓库根 `RELEASE-CHANNEL.json`，经 `UpgradeService` trait 注入 `arbitrate-tui`，供 CLI 与 TUI 共用同一发布配置与 24h 缓存身份 |
| 剪贴板抓图 | `internal/clipimage/`（1 源码 / 3 测试） | 196 | 313 | 归 `crates/arbitrate-tui/src/clipimage.rs`（含文本剪贴板无 C FFI 命令适配器），由 `src/cli/` 装配 `GrabImage` 回调 |
| CLI 交互接入 | `cmd/seek/{main.go,pathprompt.go}`、`internal/skillcli/drafts.go`、`internal/keymap` 渲染 | ~500（增量） | ~600（增量） | 替换 M2 中 `-upgrade*` 与裸交互 TUI stub；接入 `maybe_windows_path_prompt`、`cleanup_stale_old`、`drafts show` 相似度差异、`help::usage` 更新与 `pathop` UNC 保护 |
| **M3 有效合计** | — | **~13.9k** | **~15.9k+** | 全部交互测试以 Rust `TestBackend` + 状态转换断言 + 人工审查快照重写，零 Go/teatest 运行 |

**核心约束**（总纲约束 1–14 与 [DECISIONS.md](../DECISIONS.md) `D01`–`D20` 在本阶段的落点）：

1. **严格分层与单静态二进制（约束 5、8、D02、D05）**：
   - `arbitrate-core` 与 `arbitrate-state` 保持纯层零网络、零 UI、零 `tokio`；继续通过 `tests/dependency_graph.rs`（默认与 `--all-features`）及 `cargo deny --workspace --locked check`。
   - `arbitrate-tui` 仅允许依赖 `core`/`state`/`tools`/`deepseek`/`llm`/`agent`，**禁止依赖 `arbitrate-surfaces`**；`skilldistill` 归 `arbitrate-agent`，不破坏 `state` 纯层边界。
   - **严禁引入任何破坏 Linux musl 静态二进制的 C 库**：若选用 `syntect` 必须关闭默认 `onig` C 特性（仅用纯 Rust `default-fancy` / `fancy-regex`）或选用纯 Rust 轻量高亮；剪贴板图片与文本读取采用无 C FFI 平台命令协议（不引入链接 X11/Wayland 动态库的系统剪贴板 crate）；CI 持续执行 `readelf` 校验产物无 `PT_INTERP` 与无 `DT_NEEDED`。
2. **Inline 模式、实时区高度上限与无鼠标捕获（对齐上游 `internal/tui/run.go` 与 `docs/pitfalls.md`）**：
   - 使用 **`ratatui::Viewport::Inline` + `Terminal::insert_before`**，**不开启 alt-screen、不开启鼠标捕获**，将历史滚动、鼠标滚轮与划词复制交给终端原生 scrollback。
   - **实时区硬高度上限与安全分块提交**：Inline 模式 live region 不得超过当前终端高度（避免渲染器无法向上回滚导致流式冻结）；流式正文/思考/工具预览超限且处于安全围栏边界（`!unclosed_fence`）时经 `insert_before` 分块刷入 scrollback。
   - **禁止尾部空行垫底**（避免 Inline 漂移回归）；**禁止任何状态栏或底行软换行**（状态栏预留宽字符/ambiguous glyph 余量，杜绝尾行折行触发顶栏残影）；`-resume`/`-continue` 启动前按实际终端宽度（非 TTY 回退 80）一次性向 stdout 输出历史回放，并与实时提交共用同一组块渲染函数。
   - **启动前终端主题探测防挂死**：仅当 stdin/stdout 均为 TTY 且主题为 `auto`（无 `--theme` 显式值且无 `SEEK_STYLE=dark|light` 覆盖）时，在进入 raw mode 前带短超时探测终端背景，**非 TTY / 管道 / Windows `CONIN$` 绝不发 OSC 11 探针**（默认回退 `dark`）。
3. **前缀缓存、锁定成本与上下文窗口纪律（约束 2、3、D03、D04）**：
   - `/clear`/`/new` 重建 Agent 时仅热重载 `skills`（使新安装技能进入新会话清单），`AGENTS.md`（`projectmd`）维持“启动时加载一次、会话内不热重载”语义。
   - 状态栏费用直接读取 `Tracker::cumulative_cost()`，绝不按当前切换后的模型或当前峰谷时段追溯重算；上下文窗口百分比使用最近完成轮的 `Tracker::last().prompt_tokens`。
   - `/compact` 成功后记录摘要调用的用量，再调 `Tracker::seal()` 清零 `last()`，保留累计用量与锁定成本。启用持久化时，父会话保留完整历史，子会话以用户摘要和助手确认两条消息继续对话。切换规则见 §3.3。
4. **独立发布与自升级契约（约束 14、D20）**：
   - 单一事实源 `RELEASE-CHANNEL.json` 由 CLI、TUI（经 `UpgradeService` 注入）与 M6 发布流程共用；**绝对禁止**以 `whyiyhw/seek` 作为发布源或回退源，也不得从上游 tag 推断 Rust 存在更新。
   - **严格三层校验顺序**（详 §3.1）：① 发布源配置与禁用源校验（`whyiyhw/seek` 硬拒；`owner`/`repo` 空则自动探测静默跳过、显式命令报错，**`--force` 不可绕过**）→ ② dev 构建保护（编译期未设 `ARBITRATE_RELEASE_BUILD=1` 或版本含 dev 标识默认拒覆写，**`--force` 仅豁免此步**）→ ③ 网络拉取 + SemVer 比较 + 6 平台精确资产名 + `checksums.txt` 完整资产名 SHA-256 + 精确二进制名解包（128 MiB 上限）+ 同目录临时文件原子替换（**`--force` 均不可绕过**）。
   - 网络与认证边界：可选 `GITHUB_TOKEN > GH_TOKEN` Bearer 认证（绝不随跨主机重定向泄漏至无关 CDN）；总超时 120s / 响应头超时 30s（启动后台探测 8s）；不手动设 `Accept-Encoding: gzip`；权限不足返回平台专项提示（Unix `sudo arbitrate -upgrade` / Windows 管理员 PowerShell）。
   - 24h 检查缓存 `~/.arbitrate/upgrade-check.json`（`schema_version = 1`）绑定 `(channel_owner, channel_repo)`，换渠道自动失效；受 `SEEK_NO_UPGRADE_CHECK` 与 `--no-save` 约束。
5. **技能提炼安全铁律与去重不变量（`skilldistill`）**：
   - 手动 `/distill` 的记忆候选支持 `y/n/e/q`，技能候选经 L0–L2 后由用户以 `y/n/q` 审阅，确认后仅写入 `DraftStore`。`--dry-run` 只预览技能 L0–L2 结果，不提炼记忆、不开审阅框、不写盘。两种模式都先检查项目记忆是否可用。
   - 自动 `AutoHook` 由 `$SEEK_AUTO_SKILL_DISTILL` 控制，默认关闭。TUI 与 headless 共用会话启动入口。候选必须通过 L3 过滤才进入 L4 草案合并。只允许写项目周期文件、`DraftStore` 草案区及 `skillstats` 遥测，禁止直接安装。
   - `recurrence` 只累计独立会话。使用 `Store::list_project` 排除 `/branch`、`/compact` 派生会话，写入时再按 `session_id` 去重。
6. **M3 `--no-save` 禁写矩阵扩展（承接 `D10` 与 `m2-state-schema.md` §9.1）**：
   - `--no-save` 交互运行禁止自动创建、覆盖或追加 `$SEEK_HOME`、`SEEK_SESSIONS_DIR` 与 `<canonical_project>/.arbitrate` 下的任何产品管理文件：
     - 后台 24h 升级探测禁止写 `upgrade-check.json`；
     - `skilldistill::AutoHook` 跳过周期文件、草案与 `skillstats` 写入；
     - `maybe_windows_path_prompt` 跳过（不修改 `config.json`）；
     - `/clear`、`/new` 与 `/compact` 仅更新内存，不创建会话文件或检查点。`/branch` 明确提示持久化已关闭，不创建分支；
     - 剪贴板抓图使用系统临时目录下的专用子目录，清理仅限本程序的截图；
     - 无 `MemoryProject` 时，`/distill` 和 `/distill --dry-run` 均提示不可用，不启动提炼或写入草案。用户显式调用 `/setup`、`/lang` 的配置写入单独验收。
7. **Windows 终端、IME 与粘贴安全边界（约束 9）**：
   - 50ms Enter→换行粘贴守卫仅在 Windows legacy conhost 自动启用（检测排除 `WT_SESSION`、`TERM_PROGRAM`、`ConEmuPID`），`$SEEK_LEGACY_CONHOST_INPUT` 可显式覆写，避免 Windows Terminal + 中文 IME 回车上屏误变换行。
   - 空 bracketed-paste 事件与直通 `Ctrl+V`/`Ctrl+Shift+V` 均触发剪贴板图片抓取；Windows PowerShell 抓图路径经 `SEEK_CLIPIMAGE_OUT` 环境变量传递，禁止走 `-Command` argv；支持 `$SEEK_KEYLOG=<file>` 可选原始按键诊断日志（未设时零开销）。
   - Windows 首次交互启动 `maybe_windows_path_prompt` 仅在 Windows + TTY + `!cfg.path_prompt_done` + `!flags.no_save` 触发，写用户 PATH（无广播）并置 `path_prompt_done = true`；不重复实现 M2 `-install`。
8. **M4/M5 占位红线与品牌适配（约束 10、12、D18、D19）**：
   - `/goal`、`/agents`、`/worktrees`、状态栏 subagent/cron/goal 徽章、`SubagentWake` 通道与交互完成 webhook 通知全部通过 `Option<Arc<dyn ...>>` 占位；M3 注入 `None`，命令显式输出不可用/待 M4 实现提示并保持会话正常，禁止崩溃或静默 no-op。
   - 欢迎横幅、退出恢复提示（`arbitrate --resume <id>`）、`/help about`、`/diagnose`、CLI `Usage:` 与提示文案适配 `arbitrate` / `~/.arbitrate` / `.arbitrate`；保留 `SEEK_*` 环境变量（`SEEK_HOME`、`SEEK_LANG`、`SEEK_STYLE`、`SEEK_KEYLOG`、`SEEK_NO_UPGRADE_CHECK`、`SEEK_CLIPBOARD_IMAGE_CMD`、`SEEK_CLIPIMAGE_OUT`、`SEEK_LEGACY_CONHOST_INPUT`、`SEEK_AUTO_SKILL_DISTILL`、`SEEK_SKILL_DISTILL_MODEL`）、DeepSeek 名称及协议标识。

**阶段边界**：

- **归 M3**：首周技术 Spike 与依赖锁定、`arbitrate-tui` 全量交互界面（Inline 模式、双主题、欢迎横幅、Markdown/代码块/diff 渲染、输入区、`keynorm` + 用户键位表、多行与图片粘贴、`@` 路径补全、情境提示与建议回复 placeholder、状态栏、审批/AskUser 单批/`/distill` 审阅/帮助浮层、全部 29 个斜杠命令含 M4 占位、双行退出统计与 `$SEEK_KEYLOG`）、`clipimage`、`arbitrate-agent::skilldistill`（手动 + `AutoHook`）、`skill drafts show` 相似度差异、`src/upgrade/` + `RELEASE-CHANNEL.json` + CLI `-upgrade*` + TUI `/upgrade` 与 24h 检查缓存、Windows 首次交互 PATH 提示及 `pathop` UNC `..` 保护收口。
- **明确留 M4**：`subagent`（真实 `AgentSpawner`、`Tracker::adopt_child`、`/agents` 与状态栏实时数据及 `SubagentWake` 注入）、`worktree`（`/worktrees` 注入）、`goal`（`GoalJudge` 与 `/goal` 自动循环注入）、`autopilot`、`routines`（cron 徽章与 `SessionNotifier` webhook 注入）、4 个保留工具与 `worktree`/`cron`/`agents` CLI。
- **明确留 M5**：`rpc`/`acp`/`controlplane(serve)`、`servecli`/`keyscli`、`-dream`/`-dream-write` 与 `memory/dream.go`、`-benchmark`、ASR/TTS 语音前端、冻结 `assets/webfrontend.html` 接口契约适配。
- **明确留 M6**：Rust eval/benchmark、在线前缀缓存正对照、存量 `reference/upstream/` Go 文件清理、正式发布仓库 `RELEASE-CHANNEL.json` 与 `ARBITRATE_RELEASE_BUILD=1` 预检及三平台正式发布构建。

**阶段末交付物**：

1. `arbitrate-tui` 完整交互式终端前端 + `clipimage` + `arbitrate-agent::skilldistill` + `src/upgrade/` + `RELEASE-CHANNEL.json`。
2. 根 binary `arbitrate` 裸交互启动进入 TUI（`arbitrate`、`-resume`、`-continue`、`-plan`、`-yolo`、`-no-save`、`-theme`、`-model`、`-provider` 全打通），支持 `/plan`、`/undo`、`/redo`、`/restore`、`/distill [--dry-run]`、`/upgrade`、`/model [id|refresh]`、`/review`/`/code-review`、剪贴板贴图、`@file`/`@img.png`/`@report.pdf`、建议回复 placeholder 与权限/AskUser 弹窗。
3. CLI `-upgrade`/`-upgrade-force`/`-upgrade-dry-run`/`-upgrade-check`、`arbitrate skill drafts show` 相似度差异、Windows 首次交互 PATH 提示全部可用。
4. 完整 Rust `TestBackend` 状态转换与人工审查快照测试、模拟 Release 服务自升级端到端验证（含旧版→新版替换执行）、三平台原生 CI（含 Linux musl 无动态依赖检查）与三平台终端手测清单（含 `guide-windows` 场景）。

**准入前提（已对照 `main @ 614dc11` 实际源码核验）**：

- `arbitrate-core` 已具备：`config::Config`（含 `path_prompt_done`/`suggest_reply`/`language`/`session_notify_seconds`/`default_provider`/`providers`）、`keymap::{Action, KeyMap, Binding, all_actions, is_reserved_key, load}`、`pathop::{WindowsBackend, clean_windows, ensure_in_path, is_in_user_path, is_in_path}`、`pricing::{current_tier, next_transition, tier_label, format_cost, OPENCODE_GO_MODELS}`、`budget`、`cache::Tracker`（含 `seal`/`last`/`cumulative`/`cumulative_cost`/`hit_ratio`/`saved_tokens`/`summary`）、`i18n`、`diff::unified`、`imgrefs`/`filerefs`。
- `arbitrate-tools` 已具备：`callbacks::{ApprovalRequest, ApprovalDecision, ApprovalCallback, AskQuestion, QuestionOption, AskAnswer, AskUserCallback}`、`askuser::{Policy, Mode, Batch, SingleAskCallback}`、`permission::{Policy, Preference, Workflow}`、`cancel::{CancelSource, CancelSignal}`。
- `arbitrate-agent` 已具备：`Agent::{prompt, messages, reset, summarise, set_model, set_effort, set_mode_label, predict_next, attach_predicted_next, cancel, wait_idle}`、`distill::{Distiller, ChatClient}`、`suggester::Predictor`、`fileroute::Router`、`hooks::{Registry, Observer, SessionStartEvent}`、`memory_hook::MemoryHookOptions::observe_results`（已预留 `Option<mpsc::Sender<ObserveResult>>`）、`session::{SessionBuilder, SessionRuntime}`。
- `arbitrate-state` 已具备：`skillmgr::DraftStore::{write_draft, strengthen_draft, gc_drafts, list_drafts, read_draft, delete_draft}`（其中 `strengthen_draft` 已实现按 `session_id` 去重防 `recurrence` 双重计数、`recurrence >= 2` 晋升 `reviewable` 与跨项目自动升级 `suggested_scope = "user"`）、`skillstats::{StatsWriter, aggregate_funnel}`。
- `src/cli/` 已具备：`-upgrade`/`-upgrade-force`/`-upgrade-dry-run`/`-upgrade-check` 参数解析与短路槽位（`src/cli/mod.rs:83-86`）、`--theme` 校验（`src/cli/mod.rs:95-102`）、裸交互向导门控（`src/cli/headless.rs:172`）、`draft_show`（`src/cli/subcommands/skill.rs:897`）、`catalog::Refresh`、`vision` 与 `trust`。

---

## 2. 工作分解（WBS）

```
M3
├── M3.0 首周技术 Spike、前置适配与依赖锁定（阻塞 M3.1–M3.4）
│   ├── S1 tokio::select! 事件合流 + ratatui::Viewport::Inline / insert_before 实测
│   ├── S2 Markdown + 纯 Rust 代码高亮选型门禁（禁 onig C 依赖，显式布局规格 + TestBackend 验收）
│   ├── S3 Elm 映射约定（纯函数 Model/Msg/Effect + 异步 Effect 驱动器）
│   └── S4 前置适配：pathop UNC 保护、SessionRuntime 交互扩展、M3 纯 Rust 依赖锁定与 musl/dependency_graph 复验
├── M3.1 批 A：独立发布升级系统 + 剪贴板抓图 + Windows 交互 PATH（依赖 M3.0）
│   ├── A1 RELEASE-CHANNEL.json、SemVer、6 目标平台映射、checksums.txt、tar.gz/zip 精确解包、原子替换与 Windows .old 清理
│   ├── A2 upgrade-check.json（schema_version=1 绑定发布源）、CLI -upgrade* 接入与启动 cleanup_stale_old
│   ├── A3 clipimage（三平台默认抓图 + SEEK_CLIPBOARD_IMAGE_CMD + SEEK_CLIPIMAGE_OUT + 24h GC）与文本剪贴板无 C FFI 适配器
│   └── A4 Windows 首次交互启动 maybe_windows_path_prompt（pathop 可注入后端 + --no-save 守卫）
├── M3.2 批 B：技能提炼与草案相似度（arbitrate-agent::skilldistill + skillcli，依赖 M3.0，可与 M3.1 并行）
│   ├── B1 L0 机械门控、提取提示与解析、VerifyEvidence、L2 trigram Jaccard 与 nearest_skill、Distiller 与自动路径专用的 L3 过滤
│   ├── B2 AutoHook（默认关闭，项目周期、独立会话筛选、L4 草案合并、去重与遥测），接入共享 SessionStart
│   └── B3 CLI `arbitrate skill drafts show <name>` 接入 nearest_skill + diff::unified
├── M3.3 批 C：TUI 核心引擎、样式、渲染与输入区（arbitrate-tui 上半，依赖 M3.0–M3.1）
│   ├── C1 双主题调色板（dark/light 对比度守卫、启动前终端背景探测）、arbitrate 渐变横幅动画、Markdown/代码/diff 渲染、思考折叠、安全分块提交
│   ├── C2 Inline 运行时（Viewport::Inline + insert_before）、Model/Msg/Effect 事件循环、启动前 resume 回放、双行退出 summary 与 $SEEK_KEYLOG
│   ├── C3 多行输入区、keynorm + ~/.arbitrate/keybindings.toml、输入历史、多行粘贴折叠、legacy conhost 50ms 守卫、图片粘贴（Ctrl+V + 空粘贴）、@ 路径补全、情境提示与建议回复 placeholder
│   └── C4 自适应优先级裁剪状态栏（模型/effort/模式与 PLAN 计数/实时流统计/上下文预算/命中率+锁定成本/峰谷倒计时/升级提示/M4 占位徽章）
├── M3.4 批 D：交互模态框、29 个斜杠命令与根 CLI 接线（arbitrate-tui 下半 + src/cli/，依赖 M3.1–M3.3）
│   ├── D1 权限审批模态框（含 diff 滚动与 y/a/n）、ask_user 单问单多选/自由文本模态框、ask_user v2 批量垂直栈模态框、Plan 任务列表渲染
│   ├── D2 /distill 记忆审阅（含编辑与重叠告警）、技能草案审阅及 --dry-run 报告、memory_observe 通知、/help 主题选择器与浮层
│   ├── D3 全部 29 个斜杠命令（26 个完整实现 + 3 个 M4 trait 占位）与二级子命令菜单补全
│   └── D4 根 CLI 裸交互接入 arbitrate_tui::run、权限升级 Deny→Ask、复用 B2 的会话启动注册，回调/通道/OpenCode 刷新/后台 24h 升级探测全接线与 SessionRuntime::shutdown 收尾
└── M3.5 阶段验收与三平台终端手测收口（依赖 M3.0–M3.4）
```

### M3.0 首周技术 Spike、前置适配与依赖锁定

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| **S1 事件循环、终端安全恢复与 Inline 模式 Spike** | 在 `arbitrate-tui` 验证 `tokio::select!` 多源事件合流（终端 `crossterm` 专用阻塞读线程通道 + Agent `mpsc::Receiver<Event>` + 审批/AskUser 通道 + 1min 状态栏/150ms 横幅定时器 + M4 唤醒替身通道），验证背压、快速取消（`Esc`/`Ctrl+C`）；**隔离阻塞 I/O**：文件树 `@` 扫描、剪贴板子进程与 `SessionWriter`/检查点磁盘写均放 `spawn_blocking` 或专用线程，绝不阻塞 `current_thread` async 帧循环；实现可重入 `restore_terminal_best_effort()` 并在正常退出、panic hook、外部 `SIGINT`/`SIGTERM` 优雅与强制退出（`std::process::exit` 之前）均保证恢复 raw mode；实测 `ratatui::Viewport::Inline` + `Terminal::insert_before` 在高度动态增减与实时区硬高度上限保护下的重绘无残留与无漂移 | 最小可运行原型 + `TestBackend` 取消/背压/动态高度/超限分块单测全绿；退出、panic 与信号强制退出路径均验证终端状态恢复 |
| **S2 Markdown 与代码高亮 Spike（最高风险门禁）** | **先定义显式文本与布局规格**（固定终端宽度 `40`/`80`/`120`、dark/light 配色、覆盖标题/多级列表/引用/表格降级/围栏代码高亮/diff `+`/`-` 着色/长 URL 换行/中文全角与 emoji 宽字符/窗口 resize），评估 `pulldown-cmark` + 纯 Rust 高亮（`syntect` 禁用 `onig` 仅用 `default-fancy`，或纯 Rust 词法高亮）对比体积、编译时长与 musl 静态兼容性 | 单元格宽度不越界、无宽字符劈裂、resize 无残留、`TestBackend` 单元格断言 + 人工审查快照通过，**确认选定方案并写入 [DECISIONS.md](../DECISIONS.md)**；严禁仅录制当前输出自证 |
| **S3 Elm 映射与可测试性约定** | 固化 `Model`（纯状态）+ `Msg`（所有外部/用户/异步输入）+ `update(msg) -> Vec<Effect>`（纯同步状态转换）+ `render(&Model, Frame)` + 异步 `Effect` 执行器，使全部键盘、菜单、模态框、流式事件、状态栏、粘贴与命令逻辑无需真实 TTY 即可毫秒级确定性测试 | 编写状态机测试驱动 helper（替代上游 `teatest`）并通过冒烟用例 |
| **S4 前置适配与依赖锁定** | ① `arbitrate-core::pathop`：`clean_windows` 固定 UNC `\\<host>\<share>` 卷根免被 `..` 弹出，对齐 Windows PATH 的 Unicode 简单大小写折叠比较；② `SessionRuntime` 按 §3.3 支持新建、完整历史分支与摘要子会话切换，接入检查点、记忆、预测回流与交互策略回调，复用 `MemoryHookOptions::observe_results`，保留 M2 公开接口；③ `src/cli/subcommands/{skill,memory,hooks}.rs` 抽取可注入 `stdout: &mut dyn Write, stderr: &mut dyn Write` 的执行入口（原 CLI 入口透传 stdio），为 TUI `/skill`/`/memory`/`/hooks` 提供缓冲捕获、杜绝 raw mode 下直接 `println!()` 破坏界面；④ 锁定 M3 纯 Rust 依赖（`ratatui`、`crossterm`、`unicode-width`、`pulldown-cmark`、选定纯 Rust 高亮、`insta` 仅 `dev-dependencies`） | 复核父会话可恢复、切换失败保留原会话及 `--no-save` 行为。`cargo check/clippy/test --workspace --locked`、`tests/dependency_graph.rs`（默认与 `--all-features`）、Linux `cargo-deny` 与 `x86_64-unknown-linux-musl` 静态产物 `readelf` 检查全绿 |

### M3.1 批 A：独立发布升级系统 + `clipimage` + Windows 交互 PATH

| 参考包 | 源码行 | 测试行 | 目标 Rust 模块 | 职责与精确行为边界 |
|---|---|---|---|---|
| `internal/upgrade`（9 文件） | 1,079 | 883 | `src/upgrade/{mod,channel,version,asset,checksum,archive,github,checkcache,replace}.rs` + `RELEASE-CHANNEL.json` | 嵌入仓库根 `RELEASE-CHANNEL.json`；严格执行三层校验（禁用源/空源 → dev 构建保护 → SemVer/6 平台精确资产名/`checksums.txt` 完整资产名 SHA-256/精确二进制名 128 MiB 上限解包）；SemVer 解析同时接受裸版本、`v` 前缀与 `arbitrate 0.1.0` / `v0.1.0 · rev` 显示串；HTTP 客户端默认 120s 总超时 / 30s 响应头超时（启动探测 8s），`GITHUB_TOKEN > GH_TOKEN` 仅发给配置发布源（跨主机重定向不透传），不手动设 `Accept-Encoding: gzip`；临时归档与解包二进制强制落于 `resolve_exe_path` 同目录保证同文件系统原子 `rename`；Windows `.old` 替换、失败回滚与启动 `cleanup_stale_old`；`PermissionDenied` 输出平台专项提权提示；`~/.arbitrate/upgrade-check.json`（`schema_version = 1`，绑定 `channel_owner`/`channel_repo`，24h TTL，`--no-save` 禁写） |
| `cmd/seek/main.go`（upgrade 短路） | ~70 | ~150 | `src/cli/mod.rs` + `src/cli/upgrade.rs` | 替换 M2 `-upgrade`/`-upgrade-force`/`-upgrade-dry-run`/`-upgrade-check` stub，保留总纲短路顺序（`-yolo`/`-plan` 互斥 → `-version` → `-upgrade*` → `-upgrade-check` → `-install`）；短路之后调用 `upgrade::cleanup_stale_old(exe)`；`-upgrade-check` 无论是否最新均写 stdout 并 exit 0（仅错误写 stderr exit 1）；`-upgrade*` 进度与结果写 stderr，`AlreadyLatest` 返回 exit 0，其余错误 exit 1；不要求 API key、不初始化 provider/session |
| `internal/clipimage` | 196 | 313 | `crates/arbitrate-tui/src/clipimage.rs` | `grab(ctx, opts)`：优先 `$SEEK_CLIPBOARD_IMAGE_CMD`，否则平台默认（macOS `osascript`、Linux `wl-paste`→`xclip`、Windows `powershell -NoProfile -NonInteractive -STA -Command` 且路径仅经 `SEEK_CLIPIMAGE_OUT` 传递）；`clip-*.png` 24h 清理；无图返 `ErrNoImage`、无抓取器返 `ErrNoGrabber`；`--no-save` 使用系统临时目录下的专用子目录，禁止清扫共享临时目录；同文件提供零 C FFI 文本剪贴板命令读取器（`pbpaste`/`wl-paste`/`xclip`/`powershell Get-Clipboard`） |
| `cmd/seek/pathprompt.go`（交互提示） | ~55 | ~120 | `src/cli/pathprompt.rs` | `maybe_windows_path_prompt`：仅在 Windows + 交互入口 + TTY + `!cfg.path_prompt_done` + `!flags.no_save` 触发；消费 `core::pathop::WindowsBackend`；已在用户/进程 PATH 时静默置 `path_prompt_done = true` 保存；否则向 stderr 提示 `[Y/n]`，确认后调 `ensure_in_path`（不发广播）并保存 `path_prompt_done = true` |

**批 A 独立验收判据**：
- 模拟 Release HTTP 服务全覆盖 6 目标资产选择、dry-run 零修改、错误 checksum / 缺失资产 / 包内二进制名不匹配 / 超 128 MiB / `whyiyhw/seek` 源 / 未配置源全部拒收并保留原二进制；一次真实可执行旧版→新版替换后可执行且 `-version` 正确（含 Windows `.old` 替换与下次启动清理）。
- `tests/cli_upgrade.rs` 验证 `-upgrade*` 四 flag 组合、dev 构建保护与 `--force` 仅豁免 dev 保护、`AlreadyLatest` exit 0、`-upgrade-check` stdout exit 0、渠道切换缓存失效、`SEEK_NO_UPGRADE_CHECK` 与 `--no-save` 零写入。
- `clipimage` 跨平台 seam 单测覆盖三平台默认命令、Windows 含空格/单引号路径走 `SEEK_CLIPIMAGE_OUT`、24h GC 与无图降级；`maybe_windows_path_prompt` 经内存 `WindowsBackend` 覆盖全部 6 条分支且 `--no-save` 零修改 `config.json`。

### M3.2 批 B：技能提炼（`arbitrate-agent::skilldistill`）与草案相似度

| 参考包 | 源码行 | 测试行 | 目标 Rust 模块 | 职责与精确行为边界 |
|---|---|---|---|---|
| `internal/skilldistill/skilldistill.go` | 842 | ~800 | `crates/arbitrate-agent/src/skilldistill/{mod,funnel,distiller}.rs` | L0 `mechanical_gate`（零 API 机械门控）；`render_transcript` 与提取提示词；`parse_skill_candidates`（剥围栏/前导散文 + 单候选 kebab 名称/字段校验，逐条记录 `Rejection`）；`verify_evidence`（引文须真实存在于 transcript）；L2 `check_novelty`（trigram Jaccard 查重与灰区判定）及 `nearest_skill(desc, body, skills) -> Option<(String, f64)>`；仅自动路径调用 L3 `Distiller::filter`（复用 `arbitrate-agent::distill::ChatClient`，默认 `MODEL_V41_FLASH` + thinking）；草案 Markdown 渲染（`-draft` 版本后缀） |
| `internal/skilldistill/auto.go`、`cmd/seek/main.go` | 558 + 接线 | ~550 | `crates/arbitrate-agent/src/skilldistill/{auto,batch}.rs`、`crates/arbitrate-agent/src/session.rs`、`crates/arbitrate-state/src/skill_distill_state.rs` | 在 `SessionStart` 通知前为具备 DeepSeek 客户端和技能集的会话注册 `AutoHook`，TUI、`-p`、`-json` 和管道输入共用。默认关闭，支持 `$SEEK_SKILL_DISTILL_MODEL`。每 8 次会话启动或距上批 7 天触发，先重置周期再异步处理窗口内最新的至多 50 个根会话。批次、提取、过滤超时分别为 10 分钟、90 秒、60 秒。L3 拒绝或失败时不合并，L4 复用 `DraftStore` 创建或强化草案，批末清理过期草案。`StatsWriter` 记录 `distill-auto` 漏斗行。`--no-save` 跳过全部写入 |
| `internal/skillcli/drafts.go`（相似度段） | ~60 | ~100 | `src/cli/subcommands/skill.rs` | `draft_show` 调用 `arbitrate_agent::skilldistill::nearest_skill` 与 `arbitrate_core::diff::unified`，按原始分数判定。相似度达到 0.35 时显示最近技能名、两位小数比值及统一 diff。低于阈值时说明未命中，正分仍显示最佳名称和分数 |

**批 B 独立验收判据**：
- 单元测试覆盖 L0 门控、非法 JSON/名称拒收、伪造引文拦截、L2 精确/灰区/新颖阈值、L3 接受/拒绝与 `nearest_skill` 排序。
- `AutoHook` 集成测试覆盖 headless 入口、默认关闭及 `--no-save` 零写入、8 次启动或 7 天触发与先重置再执行。验证 L3 过滤、L4 合并、派生会话排除、同会话去重、遥测与零直接安装。TUI 入口在批 D 验收。
- `tests/cli_skill.rs` 验证 `drafts show` 存在/不存在相似技能时的 diff 输出；`tests/dependency_graph.rs` 确认 `arbitrate-state` 仍零 provider 依赖。

### M3.3 批 C：`arbitrate-tui` 核心引擎、样式、渲染与输入区（上游 26 文件前半映射）

| 上游文件（`internal/tui/`） | 源码行 | 目标 Rust 模块（`crates/arbitrate-tui/src/`） | 职责与 Rust 重写要点 |
|---|---|---|---|
| `styles.go` + `banner.go` | 233 + 199 | `styles.rs`、`banner.rs` | `dark`/`light` 双调色板（附对比度比例单测防 muted 失退，对齐 pitfall）；启动前仅 TTY + `auto`（无 `SEEK_STYLE`）安全背景探测；`arbitrate` 渐变字母显现欢迎横幅（5 帧 150ms 动画） |
| `view.go`（渲染器与内容块）+ `replay.go` | ~900 + 88 | `markdown.rs`、`render.rs`、`replay.rs` | 基于 M3.0 S2 定案的纯 Rust Markdown/代码块/diff 块着色渲染器；`render_user_block`、`render_assistant_block`、`render_tool_result_line`（`Skill` 工具独立高亮）、思考折叠（`Ctrl+R`）与尾部行数限制；`replay.rs` 与实时提交**共用同一渲染函数**，启动前按实测宽度一次写 stdout |
| `run.go` + `model.go` + `messages.go` + `update.go` + `update_agent.go` | 87 + 1,017 + 128 + 208 + 848 | `run.rs`、`model.rs`、`msg.rs`、`update.rs`、`agent_stream.rs` | `Viewport::Inline` + `insert_before` 运行时；纯函数 `update(msg) -> Vec<Effect>`；实时区硬高度上限与 `should_chunk_commit`/`unclosed_fence` 分块提交；流式计时锚定在助手 `MessageEnd`（对齐 pitfall）；退出恢复终端并输出 `session: <id>  (arbitrate --resume <id>)` 与双行 summary |
| `update_key.go` + `keynorm.go` + `keylog.go` + `paste.go` | 812 + 36 + 52 + 181 | `input.rs`、`key_handler.rs`、`keynorm.rs`、`keylog.rs`、`paste.rs` | 多行输入缓冲（UTF-8 安全编辑/光标/历史上下翻）；**严格按键抢占序**：`helpOverlay`（任意键关闭，但 `Action::Interrupt` 仍退出）→ `pendingApproval` → **`pendingBatch`（必须先于单问 `pendingQuestion`，防残留单问状态吞键）** → `pendingQuestion` → `distillReview`（含编辑态）→ `skillReview` → `setupKeyEntry` → 通用 `picker`（`/model`/`/effort`/`/help` 主题/`/review`/`/setup` provider/二级子命令）→ `pathPicker`（`@`）→ `commandMenu`（`/`，精确别名优先，无 LCP 增益时补全高亮项）→ 普通输入与 `KeyMap`；`keynorm` 映射 `crossterm::KeyEvent` 至 `arbitrate_core::keymap` 规范串并加载 `~/.arbitrate/keybindings.toml`；`$SEEK_KEYLOG` 可选诊断日志；多行粘贴折叠（`📋 pasted N lines`）；legacy conhost 50ms 粘贴守卫（`$SEEK_LEGACY_CONHOST_INPUT`）；`Ctrl+V`/`Ctrl+Shift+V`/空 bracketed-paste → `clipimage` → `📋 image` → 提交展开 `@<path>` |
| `filepicker.go` + `placeholder.go` + `statusbar.go` + `summary.go` | 179 + 81 + 482 + 77 | `filepicker.rs`、`placeholder.rs`、`statusbar.rs`、`summary.rs` | `@` 路径扫描（上限 5,000、忽略表）与模糊高亮选择器；情境提示（yolo/峰谷/缓存健康/轮播提示）与建议回复 placeholder（含 stale turn 丢弃与 Tab 采纳）；自适应优先级裁剪状态栏（模型、`/effort`、模式/`PLAN:ANALYZE`/`PLAN:EXEC N/M`、实时流耗时与 `↓~Xtok`、基于 `Tracker::last()` 的 `ctx%`、命中率 + `Tracker::cumulative_cost()`、基于 `pricing::next_transition` 的峰谷倒计时 1min tick、升级提示、M4 占位徽章，且严格断言每行宽度 `<= width` 防软换行鬼影）；双行退出统计（行 1 会话累计含 `resumed` 标记，行 2 本次运行耗时/首 token/tok/s） |

**批 C 独立验收判据**：
- `TestBackend` + 人工审查 `insta` 快照覆盖双主题（含 light muted 对比度数值断言）、40/80/120 宽度下的 Markdown/代码块/diff/宽字符/中文、resize、实时区超限分块（不劈裂代码围栏）、resume 回放与实时渲染一致性。
- 状态机测试覆盖自定义 `keybindings.toml` 与保留键、`Shift+Tab` 模式循环、粘贴折叠与空粘贴抓图、legacy conhost vs WT IME 区分、`@` 文件菜单、过期建议丢弃、状态栏宽/中/窄宽度裁剪与每行显示宽 `<= width` 不变量、切模型后费用不重算及退出双行 summary。

### M3.4 批 D：交互模态框、29 个斜杠命令与根 CLI 接线（上游 26 文件后半映射）

| 上游文件（`internal/tui/`） | 源码行 | 目标 Rust 模块 | 职责与 Rust 重写要点 |
|---|---|---|---|
| `update_modal.go` + `view.go`（模态框与 Plan 列表） | 379 + ~810 | `modal.rs`（权限/AskUser/Setup/帮助浮层/Plan 渲染） | 权限审批内联模态框（diff 上下滚动、`y` 单次 / `a` 本会话同类型 / `n`/`Esc` 拒绝，映射 `ApprovalDecision`）；`ask_user` 单问单选/多选（Space 切换）/自由文本模态框；`ask_user` v2 批量垂直栈模态框（中途取消填充剩余题 `cancelled: true`）；**`/setup` 内联双步状态机**（通用选择器 `setup-provider` 选 provider → `setupKeyEntry` 密钥输入，`Enter` 保存 `~/.arbitrate/config.json`、`Esc` 取消，流式中拒绝打开防普通聊天被误存为密钥）；Plan 步骤列表内联渲染与 `propose` 四分支联动；`/help` 主题选择器与可滚动帮助浮层 |
| `distill.go` + `distill_skill.go` + `observe.go` | 326 + 471 + 37 | `distill_modal.rs`、`observe.rs` | `/distill` 异步提取记忆与技能候选，按 §1 分别审阅（记忆可编辑，技能仅保存、丢弃或退出）。`/distill --dry-run` 仅预览技能 L0–L2 结果；`observe_rx` 异步 `memory_observe` 结果在 scrollback 输出 muted 通知 |
| `commands.go` + `update_menu.go` + `upgradecheck.go` + `goal.go` + `subagent_wake.go` | 2,498 + 347 + 85 + 133 + 49 | `commands.rs`、`menu.rs`、`upgradecheck.rs`、`m4_slots.rs` | `/` 菜单过滤、Tab 最长公共前缀与二级子命令选择器；后台 24h 升级探测（复用 `UpgradeService` 与 `SEEK_NO_UPGRADE_CHECK`）；全部 **29 个斜杠命令**（见下表）与 M4 占位槽位 |
| `cmd/seek/main.go`（TUI 总装配） | ~280 | `src/cli/{headless.rs,tui_host.rs,help.rs}` | 裸交互入口在向导后执行 `maybe_windows_path_prompt`、加载 `keymap`、升级权限 `Deny → Ask`（非 `-yolo`）与 `askuser::Mode::Ask`、装配通道化 `ApprovalCallback`/`SingleAskCallback`/`AskUserCallback`（双向监听回复与 `CancelSignal` 防死锁）、向 `MemoryHookOptions::observe_results` 接入 `mpsc` 通道、复用批 B 的共享 `AutoHook` 注册，避免重复触发、注入 `UpgradeService`/`SubcommandRunner`/`GrabImage`/`ExpandInput`/`ExpandFiles`/`OpenCodeModels`/`RefreshOpenCodeModels`/`RebuildAgent` 并使用独立 TUI 信号协调（外部 `SIGINT`/`SIGTERM` 二次强退前必调 `restore_terminal_best_effort()`）进入 `arbitrate_tui::run`，退出必调 `SessionRuntime::shutdown().await`；更新 `help::usage()` 与 `tests/m2_headless.rs` 原 TUI stub 用例 |

**全部 29 个斜杠命令明细与 M3 行为契约**：

| 分类 | 命令与别名 | M3 精确行为与锁/`--no-save` 边界 |
|---|---|---|
| 帮助与诊断（4） | `/help`（`/?`）、`/keys`、`/diagnose`、`/lang [en\|zh]` | `/help` 无参开主题选择器、带参开浮层；`/keys` 渲染含用户覆盖的 `KeyMap::snapshot()`；`/diagnose` 报版本/OS/provider/配置/会话信息；`/lang` 切 UI 文案语言并持久化至 `config.json`（`SEEK_LANG` 覆盖） |
| 会话与上下文（5） | `/clear`（`/new`）、`/branch`、`/compact`、`/steer`（`/s`）、`/exit`（`/quit`/`/q`） | `/clear`、`/new` 重建会话并热重载 `skills`，不重读 `AGENTS.md`。`/branch` 复制完整历史，`/compact` 保留父会话并切至摘要子会话，遵循 §3.3。`--no-save` 下 `/branch` 不可用，`/compact` 只更新内存。`/steer` 中断当前流并注入新指令或提升排队消息。`/exit` 走 `SessionRuntime::shutdown()` |
| 模型与模式（5） | `/model [id\|refresh]`、`/effort [off\|high\|max]`、`/yolo`、`/plan`、`/setup` | `/model` 无参开实时目录选择器（含 OpenCode 目录），`refresh` 触发 `RefreshOpenCodeModels`；`/effort` 选择器/设置（DeepSeek 车道生效）；`/yolo`/`/plan` 互斥切换，同步更新实际权限策略和计划状态并撤销临时 `pre_approved`；`/setup` 流式中拒绝，空闲态进入内联 `setup-provider` → `setupKeyEntry` 模态写 `config.json`（不调用 stdio 向导） |
| 代码评审与提炼（3） | `/review [branch]`、`/code-review [quick\|thorough] [--fix] [--comment] [branch]`、`/distill [--dry-run]` | `/review` 为 `/code-review quick` 简写（无参开选择器）；`/code-review` 接受 `quick`/`thorough` 及旧 4 级别名（`low`/`medium`→`quick`、`high`/`max`→`thorough`），接入内置 `code-review` 技能、`--fix` 走 plan-mode `propose`、`--comment` 执行前检查 `gh` 可用性；`/distill` 流式中拒绝，无项目记忆时两种模式均不可用，其余按 §1 审阅或预览 |
| 技能、记忆与钩子（4） | `/skill <verb>`、`/skills [--used]`、`/memory <verb>`、`/hooks [verb]` | `/skill use <name>` 武装下条消息或直接发任务，其余动词及 `/memory`（`list`/`show`/`search`/`archive`）、`/hooks`（`list`/`check`/`trust`/`audit`）均经 `SubcommandRunner` 缓冲捕获 stdout/stderr 后通过 `insert_before` 提交（严禁在 TUI 内直接 `println!()`）；`/skills` 列出已加载或本会话使用技能 |
| 检查点与升级（5） | `/checkpoints`、`/restore [last\|<turn>] [--force]`、`/undo [<path>] [--force]`、`/redo [<path>]`、`/upgrade [--force] [--dry-run]` | 检查点四命令直连会话 `CheckpointManager`（`--no-save` 无管理器时清晰提示）；`/upgrade` 解析 `--force`/`-force`/`--dry-run`/`-dry-run`、流式中拒绝、异步调用注入的 `UpgradeService` 并在完成时打印结果（绝不绕过发布源/校验和规则） |
| M4 Trait 占位（3） | `/goal [<condition>\|clear]`、`/agents [--all\|types]`、`/worktrees` | 通过 `Option<Arc<dyn ...>>` 注入；M3 为 `None` 时输出明确不可用/待 M4 实现提示（`/goal` 无参或 `clear` 仍按无活跃目标处理，启动目标报不可用），绝不崩溃或静默 no-op |

**批 D 独立验收判据**：
- 状态机测试覆盖权限审批三决策与 diff 滚动、`ask_user` 单问单多选/自由文本、批量问答中途取消、`/distill` 两类审阅与 `--dry-run` 零落盘、29 个斜杠命令与二级补全菜单。验证 `/compact` 摘要消息对、父会话完整可恢复、子会话计数重置、`tracker.seal()`、`/branch` 历史复制与 `/new` 锁切换。
- 根 CLI 集成测试覆盖裸交互启动进入 TUI（含 `--no-save` 按 `D10` 三目录零写盘，剪贴板抓图落 OS 临时目录不污染 `$SEEK_HOME`）、共享 `AutoHook` 只注册一次、取消阻塞审批/AskUser 零死锁、退出时完整回收 MCP/LSP/bgjob 与释放 `<id>.lock`。

---

<a id="m35-阶段验收rust-交互行为自升级与三平台手测门禁"></a>

### M3.5 阶段验收

2026-12-22 按[验收矩阵](../m3-test-matrix.md)签收 M3。仅三平台真实终端手测延后，保留在[延后登记](../deferred.md#m3-收口核对)中，未实测，不阻塞 M4。

- [x] **M3.0 Spike 与渲染门禁闭环**：Markdown/代码高亮选型定案写入 [DECISIONS.md](../DECISIONS.md)；`TestBackend` 与人工审查 `insta` 快照在 40/80/120 宽度、dark/light 双主题（含光亮主题 muted 对比度数值断言）、CJK 宽字符、代码块、diff 着色、思考折叠与窗口 resize 下零溢出、零劈裂、零残留。
- [x] **Inline 模式、实时区上限与状态栏不变量**：确认无 alt-screen、无鼠标捕获、无尾部空行垫底；超长流式回复按高度上限在安全围栏处经 `insert_before` 分块提交；resume 回放与实时提交共用渲染函数；状态栏宽/中/窄宽度按优先级裁剪且每行显示宽度严格 `<= area.width`；切模型后锁定成本不变、`/compact` 后调用 `tracker.seal()` 清零旧 `ctx%`。
- [x] **交互输入、键位、粘贴与补全**：`keynorm` + `~/.arbitrate/keybindings.toml` 重载与保留键拒绝通过；`Shift+Tab` 模式循环、输入历史、多行粘贴折叠与提交展开、`@` 路径补全（5,000 上限）、情境提示与建议回复 placeholder（含过期丢弃）全绿；Windows legacy conhost 50ms 粘贴守卫与 WT IME 分支及 `$SEEK_LEGACY_CONHOST_INPUT` / `$SEEK_KEYLOG` 覆盖通过；空 bracketed-paste 与 Ctrl+V 贴图均解析为 `@<path>` 且 Windows PowerShell 仅经 `SEEK_CLIPIMAGE_OUT` 传路径。
- [x] **模态框、29 个斜杠命令、缓冲子命令与单写者锁事务**：审批三决策、`ask_user` 单/批量（含 `pendingBatch` 优先于 `pendingQuestion` 防吞键及中途取消）、`/setup` 内联双步状态机、Plan 任务列表与 `propose` 联动、`/distill [--dry-run]`、`/help` 浮层、流式中禁开模态守卫（`/clear`/`/new`/`/branch`/`/compact`/`/upgrade`/`/distill`/`/setup`）、全部 29 个斜杠命令（含 `/code-review` 旧别名与 `gh` 预检、`/skill`/`/memory`/`/hooks` 经 `SubcommandRunner` 缓冲捕获零直接 `println!()`、M4 3 个占位命令明确提示不可用）全绿；`/clear`/`/new`、`/branch`、`/compact` 与 TUI 退出在 `D08` 单写者锁下无锁泄漏、无父会话破坏；后台无锁 `Predictor::suggest` 零阻塞新用户输入；审批/AskUser 阻塞期取消无死锁；panic 与外部 `SIGINT`/`SIGTERM` 强制退出前必恢复终端 raw mode。
- [x] **独立发布渠道与自升级端到端（约束 14）**：模拟 Release 服务覆盖 6 目标资产选择、精确资产名与 `checksums.txt` SHA-256、精确包内二进制名、128 MiB 上限、dry-run 零改动、POSIX 原子替换与 Windows `.old` 替换+启动清理、一次真实旧版→新版替换后可执行且 `-version` 正确；硬拒 `whyiyhw/seek`、未配置发布源、缺失资产、错误校验和、非 `--force` 下的 dev 构建（验证 `--force` 不能绕过源/资产/校验和检查）；24h `upgrade-check.json` 绑定发布源且 `SEEK_NO_UPGRADE_CHECK`/`--no-save` 生效；CLI `-upgrade*` 与 TUI `/upgrade` 共用同一 `UpgradeService` 与缓存身份。
- [x] **技能提炼与草案相似度**：手动 L0–L2 及伪造证据拦截、记忆与技能审阅、`--dry-run` 预览通过。TUI 和 headless 共用的 `AutoHook` 通过默认关闭、周期重置、L3 过滤、L4 合并、独立会话去重与零直接安装验收。`arbitrate skill drafts show` 显示相似度与 diff。
- [x] **Windows 首次交互 PATH 与 `pathop` UNC 保护**：`maybe_windows_path_prompt` 经内存 `WindowsBackend` 覆盖全部 6 分支及 `--no-save` 跳过；`pathop::clean_windows` 保护 UNC `\\<host>\<share>` 免被 `..` 弹出，Windows PATH 的 Unicode 大小写比较与上游一致。
- [x] **`--no-save` 三目录无盘验收（`D10`）**：分别从目录不存在和已有数据两种基线验证。执行升级探测、剪贴板抓图、`/new`、内存 `/compact` 及启用自动提炼的启动路径，确认 `/branch`、`/distill` 与 `/distill --dry-run` 提示不可用。`$SEEK_HOME`、`SEEK_SESSIONS_DIR`、`<canonical_project>/.arbitrate` 三处目录树与字节零变更。
- [x] **分层红线、静态二进制与三平台原生 CI**：`cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo test --workspace --locked`、`tests/dependency_graph.rs`（默认与 `--all-features`，确认 `core`/`state` 纯层与 `tui` 不依赖 `surfaces`）、Linux `cargo-deny` + `x86_64-unknown-linux-musl` 产物 `readelf`（无 `PT_INTERP`、无 `DT_NEEDED`）与 `-version` 冒烟、三平台原生 CI 全绿。
- [ ] **三平台真实终端手测清单（已延后，未实测，实测后填写交付归档）**：
  - macOS（Terminal.app / iTerm2）：Inline 原生滚动与划词复制、中文/代码块 resize、Ctrl+V 截图粘贴、自定义 `keybindings.toml`。
  - Linux：musl 静态产物运行 TUI 与 `-upgrade-dry-run`、`wl-paste`/`xclip` 贴图降级、Ctrl+C 恢复终端。
  - Windows（Windows Terminal + legacy conhost，对齐 `guide-windows.md`）：WT 中文 IME 回车直接发送、WT Ctrl+V 空粘贴抓图、conhost 50ms 粘贴守卫、首次交互 PATH 提示、`-upgrade` `.old` 替换与重启清理。

---

## 3. 跨层接口契约与新增持久化 Schema

### 3.1 `RELEASE-CHANNEL.json` 独立发布契约（总纲约束 14）

固定存放于仓库根 `RELEASE-CHANNEL.json`（由 `src/upgrade/channel.rs` 编译期 `include_str!` 嵌入，CLI / TUI / M6 发布脚本共用）：

```json
{
  "schema_version": 1,
  "owner": "",
  "repo": "",
  "tag_prefix": "v",
  "artifact_prefix": "arbitrate",
  "archive_binary": {
    "unix": "arbitrate",
    "windows": "arbitrate.exe"
  },
  "archive_template": "{artifact_prefix}_{version}_{os}_{arch}.{ext}",
  "checksum_template": "{artifact_prefix}_{version}_checksums.txt",
  "targets": {
    "darwin/amd64": { "rust_triple": "x86_64-apple-darwin", "ext": "tar.gz" },
    "darwin/arm64": { "rust_triple": "aarch64-apple-darwin", "ext": "tar.gz" },
    "linux/amd64": { "rust_triple": "x86_64-unknown-linux-musl", "ext": "tar.gz" },
    "linux/arm64": { "rust_triple": "aarch64-unknown-linux-musl", "ext": "tar.gz" },
    "windows/amd64": { "rust_triple": "x86_64-pc-windows-msvc", "ext": "zip" },
    "windows/arm64": { "rust_triple": "aarch64-pc-windows-msvc", "ext": "zip" }
  }
}
```

强制校验顺序与规则：
1. **发布源硬校验（`--force` 不可绕过）**：
   - `owner.eq_ignore_ascii_case("whyiyhw") && repo.eq_ignore_ascii_case("seek")` 一律硬拒绝；
   - `owner.is_empty() || repo.is_empty()` 在开发构建合法——后台自动探测静默跳过（零请求、零写盘）；显式 `-upgrade*` / `/upgrade` 清晰报错（CLI 非零退出、TUI 报错），不发 HTTP 请求、不改文件。
2. **dev 构建保护（仅此步允许 `--force` 豁免）**：
   - 经 `build.rs` 注入编译期常量 `IS_RELEASE_BUILD`（仅正式发布流水线显式设 `ARBITRATE_RELEASE_BUILD=1` 时为 `true`，本地默认 `false`）并与版本串（空/`dev`/`unknown`/`(devel)`/`0.0.0-`）取并集判定 `is_dev`；
   - `is_dev && !allow_dev` 时在发起网络下载前即拒绝自覆写（CLI 提示 `-upgrade-force`，TUI 提示 `/upgrade --force`）。
3. **精确资产、校验和与同目录原子替换（`--force` 均不可绕过）**：
   - 目标 `tag` 去掉 `tag_prefix` 得 `<version>`，按 `archive_template` 与 `checksum_template` 构造**精确文件名**；按完整名称匹配 Release 资产与 `checksums.txt` 条目；压缩包内仅提取精确 `archive_binary`（Unix `arbitrate` / Windows `arbitrate.exe`，128 MiB 上限），禁止兜底任意可执行文件；
   - 归档下载与解包临时文件强制创建于 `resolve_exe_path` 同目录，保证同文件系统原子 `rename`（Windows `.old` 替换与失败回滚）。

### 3.2 新增持久化 Schema（遵循 `D01` / `D05`）

| 文件路径 | Schema 定义（`schema_version: u32 = 1`，Unix 秒 `i64` UTC） | 异常处理与 `--no-save` 语义 |
|---|---|---|
| `~/.arbitrate/upgrade-check.json` | `{ "schema_version": 1, "channel_owner": "...", "channel_repo": "...", "checked_at": <i64>, "latest_tag": "v..." }` | 缺失、损坏、未知版本或 `(channel_owner, channel_repo)` 与当前发布渠道不匹配时按“缓存失效”处理（不阻塞启动）；原子写 `tmp + rename`；`--no-save` 禁止落盘 |
| `~/.arbitrate/projects/<pid>/skill-distill-state.json` | `{ "schema_version": 1, "last_distill_at": <i64>, "sessions_since_distill": <u32> }` | 遵循 `m2-state-schema.md` 原子写（`0700`/`0600`）；缺失从零开始，损坏或未知版本报错并保留原文件。`--no-save` 跳过自动提炼。水位记录实际触发秒，读取上次触发秒起至本次触发秒前的历史，首次无下界。本秒提交留给下批，避免扫描后同秒更新被遗漏 |

### 3.3 核心跨层 Trait 与模块接口

| Crate / 模块 | 关键类型与签名 | 职责与解耦约束 |
|---|---|---|
| `arbitrate-tui::ports::UpgradeService` | `UpgradeService` trait（`channel_configured`、`is_dev_build`、`check`、`run`、`load_check_cache`、`save_check_cache`） | 由根包 `src/upgrade/` 实现并注入，保证 CLI 与 TUI 共享同一 `RELEASE-CHANNEL.json` 与 24h 缓存身份，且 TUI 测试全离线 |
| `arbitrate-tui::ports::M4Slots` | `GoalPanelProvider`、`SubagentPanelProvider`、`WorktreePanelProvider`、`CronBadgeProvider`、`SessionNotifier`（均以 `Option<Arc<dyn ...>>` 持有） | M3 全部传 `None`。M4 计划 1 注入 `WorktreePanelProvider`，通过 `CommandRequest::Worktrees` 异步列举并同步读取内存 `active_count`。M4 计划 3 演进 `SubagentPanelProvider`：提供非阻塞内存快照 `badge_counts(&self) -> (usize, usize)` 与 `latest_pending_notice(&self) -> Option<SubagentNoticePreview>`，异步 `query_panel(&self, AgentsQuery, CancelSignal) -> BoxFuture<'_, Result<AgentsPanelView, String>>`（`AgentsQuery::{Session, All, Types}`；`AgentsPanelView::{Rows, Types, Unavailable}` 与 I/O `Err` 分离），由 `CommandRequest::Agents(AgentsQuery)` 经 `Pending::Agents` 异步驱动；`M4WakeEvent`（`source`/`summary`）当 `summary.is_empty()` 时在 `Model::update` 中为无提交 no-op，驱动侧拦截 `source == "subagent"` 空 summary 事件 PEEK `latest_pending_notice()` 并按 `sub_sid` 去重（仅 `bg_done == 0` 时清零），渲染前同步状态栏 `agents`/`bg_done` 徽章。计划 4 接入下行目标接口。计划 6 接线调度徽章和交互通知。 |
| `arbitrate-tui::ports::CronBadgeProvider` | `badge_text(&self) -> Option<String>`、`refresh(&self) -> BoxFuture<'_, ()>` | M4 Plan 6 由 TUI 宿主提供。每秒发起一次异步刷新，前次在途时跳过下一次。宿主在阻塞池尝试只读列举，锁竞争保留旧快照，存储错误清空徽章。帧循环只读取内存中的 `cron N`，空集隐藏。 |
| `arbitrate-tui::ports::SessionNotifier` | `notify_turn_complete(&self, session_id: String, notification: Notification, cancel: CancelSignal) -> BoxFuture<'_, Result<(), String>>`、`TuiOptions.session_notify_seconds: i64` | M4 Plan 6 由 TUI 宿主注入推送适配器。阈值默认 60 秒，非正数关闭。主循环按当前流身份核对空闲回执，在推进下一轮前为达到阈值的非 Esc 取消轮生成一次 `session.completed`。网络投递由异步任务处理，退出时取消在途推送。交付失败不改会话结果。 |
| `arbitrate-tui::ports::GoalPanelProvider` | `set_active(bool)`、异步 `set_goal(session_id, condition)`、异步 `judge(condition, TurnResult, CancelSignal)`、`Startup::{resume_goal, goal_available}` | `SessionHost` 用 `GoalHandle` 更新活动标志及持久化条件，以装配时的有效 DeepSeek 模型在会话锁外独立裁决。状态栏读取模型中的轮数快照。主循环按会话 ID、目标代次、轮次版本和请求 ID 核对回执，目标活动期间抑制预测。裁判请求使用条件、本轮最后一条非空助手全文及工具次数。写入条件成功后提交首轮。Esc 支持启动、工作和裁决三个阶段，退出前排空工作并执行已受理的清除。 |
| `arbitrate-tui::ports` | `AgentHandle`（`prompt`、`prompt_files`、`messages`、`reset`、`summarise`、`set_model`、`set_effort`、`set_mode_label`、`attach_predicted_next`、`record_prediction`、`cancel`、`wait_idle`）、`Host::sync_idle`、`IdleSync` | 根 CLI 通过 `SessionHost` 适配 `SessionRuntime`，用可克隆的 `AgentControl` 在会话锁之外取消、读取轮次版本及等待空闲。TUI 不跨 await 持有 `&mut Agent`。流关闭后，宿主等待空闲并应用待生效设置，再由 `IdleSync` 将实际模型、effort 和同步错误反馈给 TUI。同步失败时停止派发待提交的下一轮。 |
| `arbitrate-tui::ports` | `TuiOptions`、`Host::command`、`CommandRequest`、`CommandResult`、`SubcommandRunner` | 交互命令通过宿主异步执行，结果由主循环按请求编号接收。`SubcommandRunner` 捕获 `skill`、`memory`、`hooks` 的 stdout/stderr。测试可注入内存替身驱动 `TestBackend`。 |
| `arbitrate-tui::run` | `run(model::Startup, run::Runtime, loop_driver::LoopChannels)`、`ports::Host` | 根 CLI 注入宿主、升级服务及子命令执行器，并在创建会话前接入工具审批、单条与批量问答和记忆观察结果通道。启动快照优先使用显式轮次和工具计数，保留子会话的零值。宿主按图片、文件顺序展开附件，提供剪贴板、预测快照、轮次与用量读数，处理模式切换、撤销预批准和交互意图。 |
| `arbitrate-tui::ports::Prediction` | `Prediction::detached`、`PredictionToken { session_id, turn_version }` | 宿主从 `SessionRuntime::history_snapshot` 取快照，释放会话锁后预测。主循环核对会话、轮次与编辑状态，单次调用 `AgentHandle::record_prediction`，由宿主复核并完成必要的持久化与内存附加。主循环不另调 `attach_predicted_next`。已开始的回写须等到确认后再提交、切会话或退出。 |
| `arbitrate-tui::clipimage` | `grab(ctx, GrabOptions)`、`default_grab_command_for(os)`、`read_clipboard_text(ctx)` | 零 C FFI 平台命令协议；`--no-save` 使用系统临时目录中的专用子目录 |
| `arbitrate-agent::skilldistill` | `mechanical_gate`、`parse_skill_candidates`、`verify_evidence`、`check_novelty`、`nearest_skill`、`Distiller`（复用 `distill::ChatClient`）、`AutoHook`（实现 `hooks::Observer<SessionStartEvent>`，通过 `Registry::register_session_start` 注册，复用 `DraftStore::strengthen_draft`） | 归 `arbitrate-agent` 保持 `state` 无网络/provider；`nearest_skill` 供 `src/cli/subcommands/skill.rs` 复用 |
| `arbitrate-agent::session` | `SessionRuntime`、`ManualDistill` | 统一管理 `D08` 单写者锁、活动会话身份和退出清理。`/new` 结束旧会话，释放旧锁并热重载 `skills`。`SessionRuntime::manual_distill` 为两种手动提炼模式检查会话空闲、账本可用及可写项目记忆和 DeepSeek 记忆提炼能力，提供记忆及可选的技能提炼资源。宿主捕获命令所需快照后释放会话锁，按 §1 执行审阅或预览。 |
| `arbitrate-core::pathop`（M3.0 最小扩展） | `clean_windows` 保护 UNC `\\<host>\<share>` 卷根免被 `..` 弹出 | 收口 UNC 与 Windows PATH 的 Unicode 大小写比较，不改变既有 POSIX / 盘符行为 |

**会话切换（S4、D3 共用）**

- 持久化时先保存父会话完整历史。`/branch` 复制历史，`/compact` 的子会话仅保留摘要消息对和系统上下文。两者生成新 ID，关联父 ID，子会话轮数与工具调用数从零开始。
- 子会话由自己的 `SessionWriter` 持锁保存。保存成功后再切换活动会话与检查点并释放父锁。失败时保留父会话及其完整历史，禁止用摘要覆盖父文件。
- 交互宿主在会话操作成功后清除旧会话的按工具类别授权和 Plan 批量预批准，再发布会话快照。`/branch` 保留当前计划步骤，`/new` 与 `/compact` 清除步骤。切换失败时保留原有授权。
- `--no-save` 下拒绝 `/branch`。`/compact` 只替换内存历史，仍按 §1 计费并调用 `Tracker::seal()`。
- 目标条件写入及回执消费与会话切换串行。`/compact` 交接活动目标的计数、起时与待判工作，有盘和无盘模式均更新目标代次。压缩成功后对待判工作按原结果重判一次，压缩失败时沿用原请求或消费暂存裁决。`/new` 和 `/branch` 的新会话从空目标开始。

---

## 4. 与锁定上游的有意偏差总表

| 上游行为（`cb27b90d`） | Rust M3 方案 | 类别与理由 |
|---|---|---|
| Bubble Tea v2（`tea.NewProgram` + `tea.Println`）+ `bubbles/textarea` | `ratatui::Viewport::Inline` + `Terminal::insert_before` + 自写多行输入缓冲与纯函数 `Model/Msg/Effect` | **技术栈等价映射**：保留 Inline 原生 scrollback 与无鼠标捕获设计，支持 `TestBackend` 零 TTY 确定性测试 |
| `glamour` Markdown 渲染器 | M3.0 Spike 审定的纯 Rust `pulldown-cmark` + 无 C `onig` 代码高亮渲染器 | **纯 Rust 静态二进制约束（D05）**：按预先定义的可读性/宽字符/无溢出规格验收，不与 Go 做像素或 ANSI 字节对照 |
| `atotto/clipboard` 文本粘贴 | 零 C FFI 平台命令读取器（`pbpaste` / `wl-paste`\|`xclip` / `powershell Get-Clipboard`） | **静态二进制保护（D05）**：避免 Linux 引入 X11/Wayland 动态链接库破坏 musl `no DT_NEEDED` 门禁 |
| 剪贴板抓图优先使用应用缓存目录，自动提炼按启动周期写入 | `--no-save` 时抓图使用独立临时目录，自动提炼不写入周期、草案或遥测 | 遵守 `D10`，避免修改受保护目录或清理无关文件 |
| `internal/upgrade` 硬编码 `whyiyhw/seek` 与 `seek_<ver>_<os>_<arch>` | `RELEASE-CHANNEL.json` 独立发布源、编译期 `ARBITRATE_RELEASE_BUILD` 区分 dev/release、硬拒 `whyiyhw/seek`、精确完整资产名与 `arbitrate`/`arbitrate.exe` 校验 | **总纲约束 14（独立发布身份）**：隔离上游仓库，消除固定 `0.1.0` 版本下的 dev 判定歧义 |
| `upgrade-check.json` / `skill-distill-state.json` 使用 RFC 3339 时间戳且前者无发布源字段 | 统一 `schema_version = 1` + 纯 `std` Unix 秒 `i64`（UTC）；`upgrade-check.json` 增加 `channel_owner`/`channel_repo` | **D01 / D05 一致性**：零 `chrono`/`time` 依赖，且换发布渠道自动失效旧缓存 |
| `internal/tui` 直接引用 `goal`/`subagent`/`worktree`/`routines` 具体类型 | `TuiOptions` 仅持有对应 trait 占位（M3 传 `None`），`/goal`、`/agents`、`/worktrees` 显式报不可用/待 M4 实现 | **总纲约束 12（阶段解耦）**：不提前引入 M4 编排实现，保持无环分层且绝不静默 no-op |
| `internal/tui/teatest` 测试框架 | `ratatui::backend::TestBackend` + 状态转换断言 + 人工审查 `insta` 快照 | **总纲约束 11**：全 Rust 离线验证，不依赖真实 PTY 或 Go 测试输出 |
| 横幅 `SEEK`、退出提示 `seek --resume`、`~/.seek/` | 品牌适配为 `arbitrate`、`arbitrate --resume <id>`、`~/.arbitrate/`；保留 `SEEK_*` 环境变量与 DeepSeek 名称 | **总纲约束 10 / 13（D18）** |

---

## 5. 风险与对策（阶段内）

| 风险 | 等级 | 对策 |
|---|---|---|
| **Markdown 与中文宽字符/代码高亮渲染偏差** | 高 | M3.0 S2 先定显式布局规格与 `TestBackend` 单元格宽度断言，再定型渲染器；单测覆盖 CJK 全角、emoji、长 URL、多级列表、嵌套代码围栏与窗口 resize |
| **Linux musl 静态二进制被 UI/高亮/剪贴板依赖破坏** | 高 | M3.0 S4 锁定依赖当日即跑 Linux `cargo-deny` + `musl` 静态构建 + `readelf` 检查；禁 `syntect` 默认 `onig`、禁 X11/Wayland 动态库 |
| **Inline 模式三平台终端差异、尾行鬼影与 Windows IME/conhost 回归** | 高 | 严禁尾部空行垫底；实时区设硬高度上限并安全分块提交；状态栏单测断言每行显示宽度 `<= width`；背景探测严限 TTY 并支持 `SEEK_STYLE`；`legacy_conhost_input_for(os)` 与空 bracketed-paste 双路径单测；三平台真实终端手测按延后登记追踪 |
| **Windows 自升级运行中二进制替换失败与 `.old` 残留** | 中 | 临时文件强制与目标二进制同目录；沿用 `.old` 重命名替换 + 失败自动回滚原 `.exe` + 启动 `cleanup_stale_old`；Windows 原生 CI 实测真实可执行文件替换与重启执行 |
| **`skilldistill` 自动路径误写已安装技能、死循环或重复计数** | 中 | `AutoHook` 类型层面无 `skillmgr::install` 权限；触发前先持久化重置周期计数；仅处理根会话，`recurrence` 按 `session_id` 在写入点去重 |
| **TUI 异步事件死锁与会话锁泄漏** | 中高 | 审批/AskUser 回调内 `tokio::select!` 双向监听回复通道与 `CancelSignal`；会话切换遵循 §3.3，退出时调用 `SessionRuntime::shutdown().await` 释放持有的锁 |

---

## 6. 工作量估计（粗）

上游参考有效规模约 **~13.9k 源码行** + **~15.9k 测试行**（Rust 按行为规格重写）。按批次粗估占比：

- **M3.0 技术 Spike、前置适配与依赖锁定**：~8%
- **M3.1 批 A（独立发布升级 + `clipimage` + Windows 交互 PATH）**：~14%
- **M3.2 批 B（`arbitrate-agent::skilldistill` + `skill drafts show`）**：~12%
- **M3.3 批 C（`arbitrate-tui` 核心引擎、样式、渲染、输入区与状态栏）**：~34%
- **M3.4 批 D（交互模态框、29 个斜杠命令与根 CLI 接线）**：~24%
- **M3.5 阶段集成验收、三平台 CI 与终端手测收口**：~8%

---

## 7. 后续（执行计划拆分与推进顺序）

M3 按 **5 份子执行计划**（存放于 `docs/superpowers/plans/`）滚动推进，每份计划独立评审、验收并经三平台原生 CI 后合入 `main`；实时状态以 [MIGRATION.md](../MIGRATION.md) 为单一事实源：

1. **Plan 1（M3.0 前置与 Spike）**：`tokio::select!` + `Viewport::Inline`/`insert_before` 原型、Markdown 与纯 Rust 高亮选型门禁（定案回写 [DECISIONS.md](../DECISIONS.md)）、Elm `Model/Msg/Effect` 约定与测试驱动、`pathop` UNC 与 Unicode 比较、`SessionRuntime` 交互单写者锁扩展、CLI 子命令输出捕获，以及 M3 纯 Rust 依赖锁定与 musl/依赖图门禁。
2. **Plan 2（M3.1，依赖 M3.0）**：`RELEASE-CHANNEL.json`、独立升级系统（`src/upgrade/`、CLI `-upgrade*`、24h 绑定渠道缓存、原子替换与 Windows `.old` 清理）、`clipimage` + 文本剪贴板无 C FFI 适配器，以及 Windows 首次交互启动 `maybe_windows_path_prompt`。
3. **Plan 3（M3.2，依赖 M3.0，可与 Plan 2 并行）**：`arbitrate-agent::skilldistill`（共用 L0–L2，自动路径增加 L3 过滤与 L4 草案合并，接入共享 `SessionStart` 并验证 headless 路径）与 `arbitrate skill drafts show` 相似度差异接线。
4. **Plan 4（M3.3，依赖 Plan 1 + Plan 2）**：`arbitrate-tui` 核心引擎（双主题调色板、欢迎横幅、Markdown/代码/diff 渲染、思考折叠、实时区高度上限与安全分块提交、Inline 运行时与 resume 回放、多行输入区、`keynorm` + 用户键位表、`$SEEK_KEYLOG`、多行与图片粘贴、legacy conhost 守卫、`@` 文件补全、情境提示与建议回复 placeholder、自适应状态栏与双行退出统计）。
5. **Plan 5（M3.4 + M3.5，依赖 Plan 2 + Plan 3 + Plan 4）**：权限审批与 `ask_user` 单/批量模态框、`/distill [--dry-run]` 交互审阅、`/help` 浮层、全部 29 个斜杠命令（含 M4 占位）、根 CLI 交互总装配与 M3 全量阶段验收（含模拟 Release 升级实测、三目录 `--no-save` 验收与三平台终端手测清单）。

接口签名、跨层契约或全局约束发生变更时，在**变更发生的同一 PR** 同步回写对应的权威文档（本文 §3、[DECISIONS.md](../DECISIONS.md) 或 [seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md) Global Constraints）；阶段进度汇总与跨阶段延后清单留到 M3 里程碑收口时统一更新。

## Review Status

- **阶段拆分 r3 通过**（2026-12-16，增量评审与修正后复核共两轮）。冻结范围仅限 M3 阶段规划，正文 SHA-256 为 `1aa70f2b685770ee7401237bd458b00f0d67c8321bfb08c418a1577c065a8578`（截至本节前，含正文末行换行，不含分隔空行）。
- 对照 `main @ 614dc11`、总纲、D08/D10 与本地 Seek `cb27b90d` 核对 §1–§7。五份计划覆盖批次职责、依赖及验收，M4–M6 延后边界见 §1。
- **会话与无盘模式**（S4、D3、M3.5）已按 `internal/tui/{commands,update_agent,commands_test}.go` 修正父会话保护、摘要子会话切换及无持久化时的命令限制，见 §1、§2 和 §3.3。
- **技能提炼**（B1–B3、D2、D4、M3.5）已按 `internal/tui/{distill,distill_skill}.go`、`internal/skilldistill/{skilldistill,auto}.go` 与 `cmd/seek/main.go` 区分手动审阅、自动过滤、独立会话去重和共享启动入口。
- 无遗留 P0/P1 或待处理 P2。可进入 Plan 1 编写，实施前须单独评审执行计划。
