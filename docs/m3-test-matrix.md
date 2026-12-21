# M3 交互终端验收矩阵

**签收状态**　五份计划均已合入。截至 2026-12-22，M3 已签收，仅三平台真实终端手测延后，各项仍未实测。进度以[迁移表](MIGRATION.md#32-m3)为准，现场证据统一填写在 [Plan 5 归档](archive/m3-plan5-tui-integration/README.md#真实终端手测)。

## 合入基线

逐项核对 [M3.5 验收要求](plans/m3-tui.md#m35-阶段验收rust-交互行为自升级与三平台手测门禁)。锁定本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`，仅静态查阅源码、同包测试和设计文档。下表链接各计划的行为覆盖记录，保留实施当时的验证范围。合入结果以对应提交及 CI 为准。

| 计划与覆盖记录 | PR 与合并提交 | 三平台通过的验收提交 | Push CI 与归档 |
| --- | --- | --- | --- |
| [1 · 前置能力](superpowers/plans/2026-12-16-m3-plan1-spike-foundation.md#实施覆盖与本地验收记录) | #21 · `d9e3e37` | `ff800f5` | [49977542766](archive/m3-plan1-spike-foundation/README.md) |
| [2 · 升级、剪贴板与 PATH](superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#实施覆盖与验证) | #22 · `cefdbe5` | `f5bf916` | [50209055480](archive/m3-plan2-upgrade-clipboard-path/README.md) |
| [3 · 技能提炼](superpowers/plans/2026-12-18-m3-plan3-skilldistill.md#实施覆盖与本地验证) | #23 · `a794b82` | `a5d5f7d` | [50303372637](archive/m3-plan3-skilldistill/README.md) |
| [4 · Inline 引擎](superpowers/plans/2026-12-19-m3-plan4-tui-engine.md#实施覆盖与本地验证) | #24 · `265ae1f` | `d1bee1d` | [50595379304](archive/m3-plan4-tui-engine/README.md) |
| [5 · 交互装配与阶段验收](superpowers/plans/2026-12-20-m3-plan5-tui-integration.md#实施覆盖与验证记录) | #25 · `22d1b91` | `d978552` | [50785492665](archive/m3-plan5-tui-integration/README.md) |

各验收提交均可从对应合并提交追溯。Plan 5 产品实现为 `5dd71ed`，后续评审和归档提交仅变更文档。合入后的 `main@22d1b91` 在运行 `50793964614` 通过 Linux、macOS 和 Windows 三个原生任务，包含 Linux 依赖审计和 musl 静态构建、Windows 运行中升级与重启。以下补充测试在该基线上新增，单独记录验收结果。

## 阶段行为核对

上游未写目录的文件位于 `internal/tui/`。Rust 用例名或测试目标指向各计划覆盖记录中的相应模块。以下自动化结果不包含人工终端操作。

| M3.5 核对项 | 本地上游或设计锚点 | Rust 验收证据及边界 |
| --- | --- | --- |
| 渲染与缩放 | `view.go`、`view_test.go`、`docs/pitfalls.md` | `markdown_spike`、`frames`、`render`、`modal` 核对双主题 40/80/120 列快照、宽字素、代码、diff、折叠、浅色对比度和浮层缩放。[D21](DECISIONS.md) 选用 pulldown-cmark 与自研词法高亮器。 |
| Inline 与退出 | `run.go`、`update_agent.go`、`chunk_test.go`、`streamend_test.go` | `inline_loop`、`runtime`、`stream`、`replay`、`status` 验证限高、围栏分块、回放、计费与恢复。信号注入、模拟终端及隔离进程覆盖错误和 panic 路径。原生滚动、复制、退出后回显待实测。 |
| 输入与附件 | `update_key.go`、`paste_test.go`、`imgpaste_test.go`、`filepicker_test.go`、`internal/keymap/`、`internal/clipimage/` | `input`、`paste`、`clipimage`、`interaction`、`suggestions` 覆盖键位及保留键、历史、粘贴、49/50 ms 守卫、空粘贴抓图、5,000 项上限和过期建议。平台命令用替身，真实剪贴板与 IME 待验。 |
| 命令与交互 | `commands_test.go`、`update_menu.go`、`approval_test.go`、`update_batch_test.go`、`guards_test.go` | `commands` 在空闲与流式状态分发 29 个命令和 5 个别名。`modal`、`interaction`、`review`、`cli_tui`、`cli_subcommands_buffered` 覆盖审批、单批问答、模式、帮助、密钥输入、评审、错误与输出分流。 |
| 会话与写入 | `persist_test.go`、`mode_test.go`、`commands_test.go`、`cmd/seek/main.go` | `session_runtime`、`tui_session`、`cli_checkpoint` 验证父会话完整、分支锁交接、授权撤销、压缩计费、预测写回、取消与关闭。设置同步失败时阻止排队请求使用错误模型。 |
| 独立升级 | `internal/upgrade/`、`upgradecheck_test.go`、总纲约束 14 | `cli_upgrade` 与根库 `upgrade::tests` 覆盖六目标选包、精确校验、24 小时渠道缓存、开发构建保护、失败保全。独立执行 `native_release_roundtrip` 以回环源验证真实副本 0.1.0 → 1.2.3。正式发布身份留 M6。 |
| 技能与记忆 | `internal/skilldistill/{skilldistill,auto}.go`、`internal/skillcli/drafts.go`、`distill_test.go`、`distill_skill_dryrun_test.go` | `skilldistill`、`skilldistill_auto`、`cli_skilldistill`、`cli_skill` 验证共享门控、周期、复核、独立来源、草案强化与差异。手动路径由 `distill_modal`、`cli_tui` 验证预览、确认、读回与不自动安装。 |
| Windows PATH | `cmd/seek/pathprompt.go`、`internal/pathop/` | `cli_pathprompt` 用内存后端覆盖首次提示分支和无盘跳过。`pathop`、`cli_install` 覆盖 UNC 卷根保护与 Unicode 简单折叠。真实首次交互提示待验。 |
| 无盘与旧目录隔离 | D10、`update_agent.go`、`cmd/seek/hooks_trust_test.go` | `cli_pathprompt::no_save_probes_and_captures_without_changing_protected_trees` 触发升级探测和临时抓图。`cli_session_nosave` 用两种提供方、缺失及已有目录验证附件、信任、自动提炼开关、内存压缩与新会话。比较用户目录、会话目录、项目数据目录和旧目录诱饵。 |
| 分层与构建 | 总纲约束 4、5、8、10、11、14 | 默认及全特性 `dependency_graph` 检查分层。Linux CI 对主程序和 Inline Spike 执行 readelf 与冒烟。M3 未新增 Go 源码、模块或工具链，未接入旧数据，三份冻结资产与 M3 实施前一致。 |
| 三平台手测 | `docs/guide-windows.md`、M3.5、Plan 5 E3 | **已延后，未实测**。后续执行时在 [归档清单](archive/m3-plan5-tui-integration/README.md#真实终端手测) 记录系统、架构、终端、实际构建 SHA、操作与观察。见[延后登记](deferred.md#m3-收口核对)。 |

## 收口补验

补验测试最终提交 `ccf9cc10a7183b4b05a7bca180db7e3749aa2814`。推送运行 `50821143304`（Windows 重跑通过）和 PR 运行 `50821159552` 的 Linux、macOS 和 Windows 原生任务均通过，含 Linux 依赖审计、musl 静态构建与 Windows 运行中升级、重启和清理。首次失败与复测记录见 [Plan 5 归档](archive/m3-plan5-tui-integration/README.md#原生-ci)。

- `commands_test.go` 的 `TestModel_Refresh`、`TestModelChoices_LiveCatalogue` 对应 [cli_tui](../tests/cli_tui.rs)。用热缓存排除启动刷新，检查不支持的提供方提示、手动刷新后仍沿用当前模型、选择器重新读取新目录、失败后保留目录和无盘缓存字节不变。两次打开选择器前后分别核对回环推理请求中的实际模型 ID，依次为 `initial → new-chat → initial → new-chat`。
- [cli_session_nosave](../tests/cli_session_nosave.rs) 逐一检查 `/branch`、`/distill`、`/distill --dry-run` 和 `/checkpoints` 的拒绝提示及零推理请求。与原有三目录快照分开验证。
- [升级测试宿主](../src/upgrade/tests/roundtrip.rs) 可用 `--nocapture` 留存版本、哈希、进程状态和清理结果。测试专用源只作用于临时副本。

补验由 PR #26 合入，合并提交为 `361cf2e`。合入后的 `main` 通过 Linux、macOS 和 Windows 三个平台的原生 CI（运行 `50835929579`）。macOS 首次未获分配运行器，重跑通过。

### 本地验证

macOS arm64，Rust 1.90.0。格式检查、工作区检查和 Clippy（`-D warnings`）通过。TUI 定向测试 206 项通过，默认与全特性依赖图测试各 9 项通过。单独运行原生升级测试，旧副本在试运行前后哈希一致，替换时旧进程仍在运行，释放请求后正常退出，新版报告 1.2.3 并正常重启。

并发构建期间，CLI 定向测试曾出现 4 项 MCP 初始化超时。构建结束后 `cli_pathprompt`、`cli_session_nosave`、`cli_tui` 同组复测 25 项通过。首次工作区全测与随后单跑 `bgjob` 测试目标时，`four_concurrent_process_jobs_have_independent_pipe_eof` 分别在 job 1 和 job 3 观测到空输出与状态值 9。单例、分组并发、整组串行和整组并行复测均通过。保留原有超时、并发和断言，执行 `cargo test --workspace --locked --no-fail-fast -- -q` 完整复跑通过，`bgjob` 10 项全部通过。间歇失败的触发原因尚未确认。`ccf9cc1` 补充第二次选择前的模型断言后，本地重跑上述三个 CLI 目标，25 项通过。

具体实现偏差见 [M3 §4](plans/m3-tui.md#4-与锁定上游的有意偏差总表)。M4 编排占位、M5 其他入口、M6 正式发布以及历史在线门控按[延后登记](deferred.md#m3-收口核对)追踪。
