# Code Review Status

- **本地评审已通过**。按用户指令再次完整评审 M3 Plan 4，本次完成 3/3 轮。上次完整评审 2/3 轮，首次增量评审 0/2，未进入其他阶段。
- [冻结计划](../superpowers/plans/2026-12-19-m3-plan4-tui-engine.md) 第 1–175 行含末行 LF 的 SHA-256 为 `e094b2997a9da1fb83db9b90fbd74523fcf067bf3b06d7a022902470f3d64f97`。未修改计划、计划评审状态和实施记录。
- 实施前及本次 HEAD 均为 `a794b8230d308ab0fc53874f8bd1c369abc4fd61`，分支 `feat/m3-plan4-tui-engine`。首次评审前代码指纹为 `7c3a29f0b9d004e595db63680566701b5d063b8c671aa51d2ef0f2f439fdcb13`。上次验收和本次复评入口的 TUI 指纹为 `75ed2272937f62f5f3485c541551fc673ad6001a5b158b15e7a9c74841467412`。
- 暂存区为空。最终验收指纹为 `37f28567cbbc18e8ac3eb5c2e3a6a605dc4fc0a0087b058169192480b9404ad9`。覆盖 `crates/arbitrate-tui` 的 43 个文件及 `tests/cli_subcommands_buffered.rs`，共 8 个已修改文件与 36 个新增文件，含清单、源码、测试和六份快照。排除计划与本记录。在仓库根目录、上述未暂存状态下执行以下命令复核。

```sh
git ls-files -m -o --exclude-standard -- crates/arbitrate-tui tests/cli_subcommands_buffered.rs | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256
```

## 评审覆盖

本次按 [代码评审规范](../workflows/code-review.md) 复核 Task 1–11。第一轮重查锁定源码、实现与用例，修复启动按键、粘贴、目录保护、菜单、流式分块和预测回写。第二轮复核全链路与阶段边界，补充 R2 运行时验证，执行验收时发现 CLI 子进程工作目录竞态。第三轮定向修复测试隔离，复跑关联检查和工作区门禁。完整评审与复核已完成。

R2 新增 `driver_retries_a_notice_once_after_zero_size_between_preflight_and_insert`，验证真实循环在写入前尺寸归零、恢复并重复 resize 后通知仅出现一次。`oversized_scrollback_preserves_the_batch_boundary_and_last_line` 验证 80 列下 830 行历史跨批次的边界、行数与末行。

静态对照本机 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`。沿用计划的[本地行为覆盖表](../superpowers/plans/2026-12-19-m3-plan4-tui-engine.md#本地-seek-行为覆盖表)与[实施用例映射](../superpowers/plans/2026-12-19-m3-plan4-tui-engine.md#实施覆盖与本地验证)。本次新增证据和结论如下，测试均在 macOS arm64 通过。

| 任务与本地锚点 | Rust 实现和验收证据 |
| --- | --- |
| 1、10 · R1/R2 · `model.go`、`guards_test.go`、`run.go`、`streamend_test.go` | `model/update/run/loop_driver/terminal`。比对 `contracts`、`inline_loop`、`runtime` 的计数恢复、读源握手、循环重复派发、取消、回压和恢复。按 M2 Schema §2.2 保留分支显式零计数。 |
| 2–4 · V1–V3 · `styles_test.go`、`banner_test.go`、`replay_test.go`、`chunk_test.go`、`view_test.go` | `probe/styles/banner/render/replay/agent_stream`。复核主题、宽度、围栏续接、思考尾段、工具完成与异常。重跑 `render/replay/markdown_spike/stream/frames`。 |
| 5–7 · I1–I3 · `update_key.go`、`update_menu.go`、`paste_test.go`、`imgpaste_test.go`、`filepicker_test.go` | `input/key_handler/filepicker/layout/paste`。复核模态优先级、附件与目录扫描。合成 5,010 项逆序列表，验证排序后只取前 5,000 项。全忽略目录读取第三项时取消，验证不读取第四项。 |
| 8 · I4 · `placeholder_test.go`、建议回复设计 §3 和 §4.4 | `placeholder/ports/update/run`。用 `suggestions` 与 `runtime` 的可暂停写入验证输入、取消、切换、退出和回写顺序，遵循 Rust 会话令牌与单次持久化语义。 |
| 9 · S1 · `summary_test.go`、`statusbar_test.go` | `summary/statusbar`。用 `status` 验证恢复、计时、峰谷、预算与裁剪。ctx 按 M3 §1 只读取最近一轮 prompt。 |
| 11 · 本地交付 | 检查 `frames` 双主题 40、80、120 列六份快照及单元格断言。40 列显示紧凑品牌，宽屏显示完整字模，菜单、输入与尾行顺序保持，未更新快照。 |

## 已解决问题

无 P0。CR-01 至 CR-09 为上次已关闭的 P1。本次新增 CR-10 至 CR-16，均已关闭。

| ID | 影响与修复 | 验证 |
| --- | --- | --- |
| CR-01 | `replay.rs` 按 Rust 持久化的 `TOOL_ERROR_PREFIX` 识别失败。`render.rs` 保留错误结果中的多段 diff，避免原因文字提到 diff 时漏画。 | `replay_renders_persisted_skill_error_with_two_diffs`、`error_reason_mentioning_diff_does_not_hide_result_diffs` |
| CR-02 | `agent_stream.rs` 在失败后停止等待动画，继续接收结算事件。多轮复用调用 ID 时从最新调用匹配结束事件，避免遗漏新结果。 | `failed_stream_flushes_tail_and_keeps_receiving_without_waiting_spinner`、`later_turn_can_reuse_a_completed_tool_id` |
| CR-03 | `input.rs` 按字素裁剪极窄输入。`layout.rs` 为交互预留一行，避免队列和输入占满三行高度后仍可盲操作审批。 | `editor_layout_clips_whole_graphemes_at_narrow_widths`、`short_view_keeps_approval_visible_above_the_editor_and_status` |
| CR-04 | `input/update/ports` 保存并恢复已派发附件的结构化范围。未安装图片展开器时明确报错，避免悄悄丢图。 | `dispatched_history_round_trips_a_path_with_spaces`、`default_host_rejects_attachments_it_cannot_expand`、`real_driver_expands_structured_images_before_files_then_dispatches_once` |
| CR-05 | `key_handler/update` 保留中断排空期间的新草稿，防止误排入后续轮次。恢复输入时撤销尚未完成的剪贴板读取。 | `enter_while_draining_an_interrupt_keeps_the_new_draft`、`restoring_the_interrupted_prompt_invalidates_a_late_clipboard_read` |
| CR-06 | `filepicker/key_handler` 高亮与排序相同的文件名匹配段。输入参数空格可交接 picker，退格离开时恢复命令菜单。补齐扫描上限和遍历中取消证据。 | `path_menu_highlights_the_basename_match_when_it_ranks_first`、`argument_separator_opens_picker_and_backspace_restores_command_menu`、`filepicker::tests` |
| CR-07 | `model/update/key_handler/run` 在回写确认时复核会话及实际轮次，串行化命令与提交。再次按 Enter 保留新草稿和首个待发意图。 | `write_acknowledgement_rechecks_both_token_fields`、`second_enter_does_not_replace_the_submission_waiting_for_a_write`、`command_dispatch_waits_for_a_pending_write` |
| CR-08 | `summary.rs` 将百万级 token 的轮次页脚及退出汇总统一为一位小数 k 格式。 | `resumed_accounting_uses_k_for_million_token_totals_and_omits_timing` |
| CR-09 | `loop_driver/run` 在流关闭时取消旧回调，退出排空期间保留已结算事件和尾段，刷新退出用量，不再派发请求。 | `queue_dispatches_latest_after_idle_and_stop_cancels_second` 验证取消后收到第二个 TurnEnd，累计两轮。另跑 `inline_loop` 取消与恢复用例。 |
| CR-10 | `keylog.rs` 在无盘模式下先解析已存在的真实父目录。此前含不存在目录、`..` 与符号链接的路径可能被改写成受保护目录内的文件。现在父目录无法确认时关闭日志。 | `no_save_keylog_does_not_resolve_an_unreachable_parent_into_a_protected_alias` 用临时目录复现，修复后无文件写入。 |
| CR-11 | `probe.rs` 临时使用可还原的原始字节输入，避免行规程转换 CR 和吞掉流控键。保留相邻 Alt+Enter 的修饰键，避免将 steer 拆成 Esc 和 Enter。 | `probe_preserves_alt_enter_and_a_split_arrow` 验证 OSC 前后的完整按键及顺序。 |
| CR-12 | `paste.rs` 与键位解析共用控制字符规范化，旧控制台的单字符 CR/LF 也遵循 50 ms 粘贴保护。 | `legacy_guard_treats_unmodified_control_runes_as_enter` 和 `interaction` 里的重绑、49/50 ms 与 IME 用例。 |
| CR-13 | `filepicker/layout` 将会话主题传入两种菜单，按 `styles.go` 和 `view.go` 区分选中行、命中片段、普通项与提示。 | `active_menu_and_matching_path_use_the_session_palette` 直接检查双主题单元格颜色和粗体，六份文本快照不变。 |
| CR-14 | `agent_stream.rs` 在分块硬阈值处保留尚未换行的疑似结束围栏。当下一段补入正文时，继续按原围栏和语言渲染。 | `a_partial_closing_fence_does_not_end_the_carried_code_block`，另跑 `stream` 与 `inline_loop`。 |
| CR-15 | `model/update/run/key_handler` 在调度时保存预测令牌，完成时同时核对发起轮次、宿主当前轮次和会话。Esc 通知取消尚未落盘的写入，仍等待宿主确认再提交。 | `prediction_must_match_the_turn_that_scheduled_it_even_if_the_host_advanced`、`escape_cancels_a_pending_write_but_does_not_bypass_its_acknowledgement`、`slow_prediction_write_allows_redraw_but_serializes_prompt_and_exit`。 |
| CR-16 | 工作区首跑因 `buffered_subcommands_do_not_leak_to_process_stdio_child` 捕获工作目录时报 `NotFound` 失败。并行用例切换进程目录后可在子进程启动期间删除该目录。`tests/cli_subcommands_buffered.rs` 让子进程使用父用例持有的临时目录。 | 默认并行与指定 5 线程各通过 5 项。工作区复跑通过，保留原输出断言。 |

## 本地验证与边界

macOS arm64，Rust 1.90.0。下表为最终验证结果，退出码均为 0。

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings`、`git diff --check` | 通过 |
| `cargo test --locked -p arbitrate-tui -- -q` | 138 通过，0 失败，0 忽略。覆盖计划 §5 全部 TUI 测试目标。 |
| `cargo test --locked -p arbitrate-agent --test session_runtime -- -q`、`cargo test --locked -p arbitrate --test m2_headless -- -q` | 分别 26 和 5 通过 |
| `cargo test --workspace --locked --test dependency_graph -- -q` 及添加 `--all-features` | 各 9 通过 |
| `cargo test --workspace --locked -- -q` | 1,573 通过，0 失败，7 忽略 |

- `clipimage` 首次 TUI 全包运行有 5 项失败，沙箱外重跑有 4 项失败。涉及 `parent_cancellation_reaps_child_and_removes_partial_output` 等待输出超时，以及 `text_preserves_utf8_and_trailing_whitespace`、`linked_cache_leaf_never_collects_or_writes_to_its_target`、`concurrent_commands_get_distinct_paths`、`unavailable_cache_falls_back_to_app_directory` 报 `ErrNoImage`。相同代码和精简 PATH 下，单线程与默认并行单独复测均为 10/10，随后 TUI 全包和工作区也通过。未改子进程逻辑、测试断言或超时预算。具体诱因未确定，记录为 P2 间歇性风险，后续若复现需采集替身启动时序。
- 工作区 HTTP 替身需绑定本机回环端口，沿用已确认可绑定端口的沙箱外环境。按未过滤报告统计，排除父测试启动的重复子进程报告。忽略项为升级子进程入口、fixture 清单和 Unicode 表重建、四项需凭据的手动在线检查。
- TUI 定向测试在仅含 Cargo 和系统目录的 PATH 下运行，找不到 `go` 和 `seek`。源码、清单和执行链无 Go、本地 Seek 或旧目录依赖。Unix 仅为已有 rustix 增加 termios、event，锁文件、根 CLI、冻结 Web 资产及 CI 配置未改。恢复提示使用 `arbitrate --resume`，保留 `SEEK_*` 和协议标识。
- `runtime` 验证无盘下三目录缺失及已有两种状态，覆盖粘贴、日志路径、预测回写与退出。旧目录仅作测试诱饵。持久化错误前缀未区分拒绝和执行失败，回放按记录展示错误，实时显示沿用 Agent 事件。
- 无未解决 P0/P1、未完成修复或待清理调试产物。P2 为上述既有剪贴板替身间歇性失败。真实宿主、根 CLI 交互、完整命令与模态、信号安装及真机终端验收归 Plan 5。

## PR #24 集成复核

- macOS Job `156113262942` 中，新建的前台根会话比启动钩子早一秒，进入蒸馏采样窗口，产生额外一条 L0 DROP。`d1bee1d` 仅调整 `tests/cli_skilldistill.rs`，改用预置子会话恢复前台请求，并验证前台历史只出现在前台请求中。保留两次独立根历史、六条统计及各阶段的精确断言。
- macOS arm64 复跑 `cargo test --locked -p arbitrate --test cli_skilldistill -- -q`，6 项通过。工作区复跑 1,573 项通过、0 失败、7 忽略。格式、工作区检查、严格 Clippy 和差异检查通过。[三平台验收记录](../archive/m3-plan4-tui-engine/README.md)。
- 在 `d1bee1d` 复核以下 45 个文件的合并指纹为 `dbc1dbc1f4dbbd4c2dfaa89c3cfc796fd6e4c940b7cf4bf7d8407a75c0b5c859`。原 44 个文件及冻结计划未变。

```sh
git diff --name-only a794b82..d1bee1d -- crates/arbitrate-tui tests/cli_subcommands_buffered.rs tests/cli_skilldistill.rs | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256
```
