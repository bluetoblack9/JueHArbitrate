# Code Review Status

## M3 Plan 5 本地评审已通过

- 本次为首次增量评审，完成 2/2 轮（继承首次完整评审 3/3 轮，未进入后续阶段）。第一轮按四组独立复查全部 D1–D8、E1–E3 及三平台 CI 风险，发现并集中修复 2 项跨平台 P0 与 15 项 P1。第二轮复核全部修复代码与测试，补抓并修复 3 项 P1（`tui_review::patch` 15,000 字节边界空白流式扫描、`AgentControl::wait_idle` 丢失唤醒死锁、`Changes::apply_and_clear` 活跃态保护），随后重跑全量本地门禁通过。
- [冻结计划](../superpowers/plans/2026-12-20-m3-plan5-tui-integration.md) 第 1–175 行含末行 LF 的 SHA-256 为 `c0030022123fccd020c6ca3946afad29689b543ea5bc63f63c0cbbc13836bef6`。正文、计划评审状态和实施记录均未修改。
- 实施前 HEAD 为 `265ae1fd015bae2a47df01079ee797aeeef3868d`，分支 `feat/m3-plan5-tui-integration`。本轮入口工作区指纹为 `e79015b35383d99cbed41f9d4ef0550d8bb208ad94779dad7f8994cec4bae012`（首次完整评审基线）。
- 最终验收指纹为 `1879799702f9ba3bd4a7970fc0c190d0f6140a39f98344044cc80df197a2b68b`。共 53 个文件（排除 `docs/reviews/`），覆盖计划、源码、测试和 CI 配置。实现提交为 `5dd71edeaa4a268312f7a68bb935823c0040dfeb`。推送提交 `8ab96a7825808b78c3778b1b7a50f7889e8d2bf4` 仅增加评审记录。可从仓库根目录直接复算已提交内容。

```sh
git diff --name-only 265ae1f 8ab96a7 -- . ':(exclude)docs/reviews/**' |
  LC_ALL=C sort -u |
  while IFS= read -r file; do
    git show "8ab96a7:$file" | shasum -a 256 | sed "s|  -$|  $file|"
  done | shasum -a 256
```

## 覆盖与复核

依据 [M3 阶段契约](../plans/m3-tui.md)、[迁移映射](../MIGRATION.md) 和冻结计划的「实施覆盖与验证记录」。本地 Seek 路径取自 `UPSTREAM-REFERENCE.local.txt`，核对锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`，只读对照源码、同包测试与计划所列设计。上游未写目录的文件位于 `internal/tui/`。

| 任务与本地上游锚点 | Rust 核查和通过的用例 |
| --- | --- |
| D1、D3 · `commands.go`、`update_menu.go`、`update_test.go`、`help_test.go`、`guards_test.go` | `arbitrate-tui` 的 commands、menu、interaction、key_handler，根包 tui_host。覆盖 29 个名称、5 个别名、错误参数、空闲及流式分发、补全、密钥遮罩、坏配置诊断和禁止覆盖 |
| D2 · `update_modal.go`、`approval_test.go`、`update_batch_test.go`、`plan_render_test.go` | modal、agent_stream、plan_bridge，覆盖审批授权边界、过期输入、分批回复、预览与计划事件。恢复沿用已提交 transcript 决策和显式 `-plan` 优先级，见 `session_runtime::explicit_plan_overrides_a_replayed_approval`、`cli_plan_resume`。不从旧记录恢复临时授权 |
| D4 · `distill_test.go`、`distill_skill_dryrun_test.go`、`internal/memory/hook.go` | tui_distill、distill_modal、observe，覆盖两种到达次序、单侧失败、拒绝覆盖、预览及确认保存。根 `cli_tui` 的两项 interactive_distill 用例经过真实 builder 和回环服务，读回记忆、草案、来源和门控元数据。试运行比较项目树与用户目录树，排除每次打开可写项目都会刷新的 `memory/manifest.json`，另验仅有一次技能请求 |
| D5 · `filepicker_test.go`、`expandfiles_test.go`、`imgpaste_test.go`、`persist_test.go`、`update_agent.go` | filepicker、vision、fileroute、session、tui_session，验证附件选择、模型切换、预测写回、分支锁和授权、压缩取消及无盘恢复。保留真实文件检查和图片、文档各自的清洗规则 |
| D6、D7 · `commands_test.go`、`streamend_test.go`、`upgradecheck_test.go` | tui_review、ports、run、tui_host、upgrade。临时 Git 仓库与 Rust gh 替身，核对参数、超时、差异边界、命令缓冲、检查点和升级终态。M4 的目标、代理与工作树按计划降级，正式发布源归 M6 |
| D8、E1–E3 · `cmd/seek/main.go`、setup、pathprompt、hooks_trust 同包测试、`run.go`、`docs/guide-windows.md` | headless 共享入口、run_with、真实终端生产入口和隔离脚本驱动。验证向导回环 ping、打印分流、三目录无盘保护、恢复、信任、双主题 40/80/120 列渲染、退出与升级。Windows 路径用替身。手测和 CI 单列于下 |

## 已关闭的 P0 / P1

下列问题均已修复并经第二轮复核与全量本地门禁验证。

| ID | 级别 | 问题及修复位置 | 复测证据 |
| --- | --- | --- | --- |
| CR-01 | P1 | `/review ` 和 Tab 不弹分支候选。interaction、key_handler 增加异步候选查询，输入变更即失效，非仓库补全不会自行发送评审 | `review_completion_queries_on_space_and_tab_but_never_submits_by_itself` |
| CR-02 | P1 | 矮窗口内选项占满后预览消失。modal 的显示和翻页共用可用区域，保留当前项及预览正文 | `short_inline_preview_keeps_the_selected_choice_and_preview_text` |
| CR-03 | P1 | 迟到的提炼结果可能截走密钥输入，触发按键记录或保存操作。interaction 在进入 setup 前取消待返回查询并作废编号 | `delayed_distillation_never_intercepts_secret_input` |
| CR-04 | P1 | 坏配置使诊断报告中止。tui_host 保留可用字段，以通用提示替代错误详情，保持坏配置原字节 | `interactive_bad_config_uses_environment_and_never_rewrites_invalid_bytes` |
| CR-05 | P1 | 准备附件时切换模型可能导致附件与实际请求使用不同模型。interaction、update 将设置延至当前派发或取消后应用 | `settings_during_attachment_preparation_wait_until_dispatch_or_cancellation`、`tui_session` |
| CR-06 | P1 | 文件选择器遇空格可附错后缀同名文件，图片注记还可能引入未选中的文档。filepicker 输出带引号引用，imgrefs、filerefs 解析完整路径。vision、tui_host、headless、fileroute 只对原始有效输入识别文档 | `selected_paths_with_spaces_reach_attachment_detectors`、`image_annotations_cannot_add_a_document_named_inside_the_image_path` |
| CR-07 | P1 | 子命令 stdout 和 stderr 均被弱化。ports、run、render 分别渲染正常输出、弱提示和错误，保留顺序 | `buffered_subcommand_distinguishes_output_diagnostics_and_error` |
| CR-08 | P1 | 切换会话误取消全局升级并丢失终态。interaction、update、run 保留全局请求和重复执行保护，取消旧会话请求 | `switching_sessions_retains_a_running_upgrade_and_its_single_completion` |
| CR-09 | P1 | 注册表断言无法证明实际分发，提炼单测没有经过宿主确认链路。补齐 commands、test_driver、run、cli_tui 的真实按键、命令与存储断言 | `every_command_spelling_dispatches_locally_from_idle_and_streaming_input`、两项 interactive_distill 测试 |
| CR-10 | P0 | `src/upgrade/tests/roundtrip.rs` 接受套接字继承非阻塞模式，在 Windows/macOS 易触发 `WouldBlock` 崩溃；并补齐 `canonical_project_root`（避免 Windows `\\?\` 路径）、`flush + shutdown(Write)`、`NO_PROXY`、校验失败保留旧版、POSIX 可执行位、Windows 仅清理对应 `.old` 及 CI PowerShell 计数校验（`.github/workflows/ci.yml`、`src/upgrade/tests.rs`） | `upgrade::tests::native_release_roundtrip`（1 passed） |
| CR-11 | P0 | `tests/cli_tui.rs` `DistillFixture::run` 在 `try_wait()` 循环前未消费 stdout/stderr，26 条回放加 `@scrollback` 超过 Windows 4 KiB 管道缓冲区会死锁；改为后台线程并发排空管道（同步调高 `tests/support/mock_http.rs` 释放等待至 15s） | `cli_tui` 全套通过 |
| CR-12 | P1 | `crates/arbitrate-core/src/{imgrefs,filerefs}.rs` 对包裹符号 `@"pic.png")`、连续逗号 `@"a.png",@"b.png"` 及 Windows 反斜杠 `@"C:\temp\pic.png"` 发生回归；改为边界识别与原始未转义回退 | `quoted_image_references_handle_wrappers_adjacent_commas_and_windows_backslashes`、`quoted_doc_references_handle_wrappers_adjacent_commas_and_windows_backslashes` |
| CR-13 | P1 | `crates/arbitrate-agent/src/agent.rs`、`src/cli/tui_session.rs`：`SessionHost::cancel`/`revoke_preapproval`/`turn_version` 依赖会话锁且 `wait_idle` 跨 `.await` 持锁；新增无锁 `AgentControl`（含 `notified.enable()` 防丢失唤醒死锁）并直接持有 `Arc<PlanBridge>` | `cancel_and_revoke_do_not_block_on_wait_idle_and_branch_revokes_plan_batch` |
| CR-14 | P1 | `crates/arbitrate-agent/src/plan_bridge.rs`、`src/cli/tui_session.rs`：`/branch` 与 `/compact` 后 `PlanBridge` 的 `state.batch` 批量预授权泄漏至子会话；新增 `PlanBridge::revoke_batch()`（`/branch` 调用）与 `/compact` 调用 `reset()` | `cancel_and_revoke_do_not_block_on_wait_idle_and_branch_revokes_plan_batch` |
| CR-15 | P1 | `src/cli/tui_session.rs`、`crates/arbitrate-tui/src/{ports,msg,update,run}.rs`：流中延迟设置应用失败在 `wait_idle` 被吞且未回写真实模型/effort；`Prepared`/`Started` 失败后排队轮次跳过 `after_prepare`；新增 `IdleSync` 同步错误并阻断错误模型派发，在 `failure()` 与 `Deferred::Send` 前排空 `after_prepare`，并保护 `Changes::apply_and_clear` 活跃态不丢失挂起设置 | `after_prepare_settings_flush_before_queued_turn_when_prepare_fails`、`idle_sync_error_reconciles_status_and_blocks_queued_prepare` |
| CR-16 | P1 | `crates/arbitrate-tui/src/{modal,distill_modal,interaction,key_handler,msg,run}.rs`：Single/Batch AskUser 按 `Ctrl+C` 误退整个 TUI、Other 自由文本模式 `Ctrl+V`/空粘贴失效、重绑 `Action::Interrupt` 在审批/问答/提炼模态失效、退出前未先释放 `Modals` 待答通道；逐项修复并补全容量 4 通道取消与端到端提案提示测试 | `ctrl_c_on_single_and_batch_cancels_without_quitting_while_approval_quits`、`ctrl_v_and_empty_paste_trigger_clipboard_in_askuser_other_editor`、`model_end_to_end_proposal_approval_distinguishes_per_call_and_per_step`、`saturated_channel_adapters_unblock_on_cancellation`、`observations_deliver_notices_and_exit_cleanly_while_sender_and_modal_remain_live` |
| CR-17 | P1 | `crates/arbitrate-tui/src/{layout,menu,interaction,ports,update,model,filepicker,agent_stream}.rs`：内联选择器 `input.pop()` 弹出空白尾行隐藏用户输入；浮层未按 `width` 换行/截断且 `Secret` 溢出 2 列、退出未清零敏感字节；`Deferred::ProductSwitch` 在预测写入挂起时丢回忆/清屏；裸 `/hooks` 未默认 `list`；`/model refresh` 区分大小写 | `inline_picker_renders_the_active_input_row_and_keeps_narrow_overlays_within_width`、`bare_hooks_defaults_to_list_subcommand`、`review_branch_escape_keeps_stream_and_chat_draft_intact` |
| CR-18 | P1 | `src/cli/{tui_review/mod.rs,tui_host.rs,tui_distill.rs}`：非仓库显式 `/review <branch>` 误退回目录评审、`diff --stat HEAD` 吞超时、15,000 字节边界空白流式扫描丢字节；`/undo`/`/redo` 用进程 `current_dir` 导致符号链接目录报 `InvalidTarget`、`/checkpoints` 接受非法参数、`/diagnose` 读旧计数、`/lang` 写失败未用 `lang.persist_failed`、dry-run L0 失败绕过 `dry_run_report` | `cli::tui_review::tests`（8 passed，含 `diff_with_whitespace_run_past_budget_followed_by_content_is_truncated` 与非仓库分支报错） |

## 验证结果

本机 macOS arm64，Rust 1.90.0（最终基线指纹 `1879799702f9ba3bd4a7970fc0c190d0f6140a39f98344044cc80df197a2b68b`）。以下通过项退出码均为 0。

| 验证 | 结果 |
| --- | --- |
| `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings`、`git diff --check` | 通过 |
| `cargo test --workspace --locked --test dependency_graph -- -q` 及 `--all-features` 同命令 | 通过（两组各 9 项） |
| `cargo test --workspace --locked -- -q` | 通过（0 failed；含 `arbitrate` lib 82 passed / 2 ignored、`tui_session` 5、`cli_tui` 8、`cli_session_nosave` 7、`arbitrate-tui` `commands` 11 / `distill_modal` 12 / `interaction` 36 / `modal` 17 / `review` 6 / `runtime` 14） |
| `cargo test --locked -p arbitrate --lib upgrade::tests::native_release_roundtrip -- --ignored --exact` | 通过（恰好 1 项，含校验失败保留旧版、POSIX 可执行位、运行中替换、重启与 `.old` 选择性清理） |
| 变更、依赖、资产和 CLI 核查 | 通过。未引入 Go 源码、依赖或工具链；`Cargo.toml`、`Cargo.lock` 与三份冻结资产（`assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`）零差异；冻结计划正文 SHA-256 一致 |

**失败复测与 P2 观察**　根包定向运行两次出现 MCP 替身初始化 `deadline exceeded`，4 项断言缺少 `fixture__raw`。其中一次已在沙箱外，不能归因于沙箱。相同参数在其他构建结束后通过，最终工作区也通过。未改超时、未跳过断言。根因尚未确认，后续 CI 观察启动时延。实施记录中的 bgjob 间歇失败本轮全测未复现。

### 推送基线复核

复核 `8ab96a7` 时工作区干净。冻结计划、锁定上游和 53 个验收文件的指纹均与已通过的增量评审一致。沿用完整评审 3/3、增量评审 2/2 的结论，未开启新一轮全量评审。定向复核会话取消和分支授权、排队派发与设置同步、评审差异截断、提炼测试的管道读取。未发现新增 P0/P1。仅更新本记录。

macOS arm64、Rust 1.90.0 下复跑以下 101 项，全部通过，退出码均为 0。MCP 初始化超时未复现。

| 命令 | 本次通过数 |
| --- | --- |
| `cargo test --locked -p arbitrate --lib cli::tui_review::tests -- -q` | 8 |
| `cargo test --locked -p arbitrate --test tui_session --test cli_session_nosave --test cli_tui -- -q` | 20 |
| `cargo test --locked -p arbitrate-tui --test interaction --test runtime --test modal --test review -- -q` | 73 |

**未解决 P0/P1、未完成改动与清理**　无。保留已验证的修复和回归测试，无临时调试改动。

**集成与签收**　已核实 GitHub Actions 运行 `50779161326` 对应推送提交 `8ab96a7`。Linux、macOS、Windows 三个原生任务均通过，包括 Linux 依赖审计及 musl 静态构建、Windows 运行中升级与重启。三平台真实终端手测按 M3 §5 和计划 E3 待验，脚本终端不替代手测。本次未归档、发起 PR 或合并。
