# M3 Plan 5 · 交互装配与 M3 阶段验收

**目标**　让 `arbitrate` 在交互终端运行 Plan 4 的 Inline 引擎。用户能在同一会话审批工具、回答问题、切换模型与工作流、执行全部 29 个斜杠命令、审阅提炼结果，安全切换会话并退出。交付覆盖 M3.4 批 D 和 M3.5，含独立升级实测、无盘验收与三平台终端手测。

## 1. 开工基线与范围

- 从 [迁移映射 §3.2](../../MIGRATION.md#32-m3) 和 [M3 阶段契约](../../plans/m3-tui.md) §1、§2 M3.4–M3.5、§3、§4、§7 起读。基线 `main@265ae1fd015bae2a47df01079ee797aeeef3868d` 已合入 Plan 1–4（Plan 4 为 PR #24）。在同一功能分支实施，保留此前已通过的引擎、存储事务和 CLI 契约。
- 每台设备依[总纲](../../seek-rust-rewrite-plan.md#重写与评审边界)先读本机 `UPSTREAM-REFERENCE.local.txt` 的路径覆盖，缺省用 [UPSTREAM-REFERENCE.txt](../../../UPSTREAM-REFERENCE.txt)。只读本地 Seek 提交 `cb27b90d2979f5f840526100b28ade586d034df9`。核对 Git 对象和本计划引用的路径，缺仓库、版本或所需内容立即停工，请开发者补齐。下文上游文件默认相对其 `internal/tui/`，其他路径从上游根起算。
- [CLI 审计](../../cli-source-audit.md)、[决策](../../DECISIONS.md) D01–D05、D08、D10、D12、D18–D21、[状态约束 §9.1](../../m2-state-schema.md) 与 [依赖图](../../../tests/dependency_graph.rs) 同时生效。沿用 Rust 1.90.0、edition 2024、现有 Tokio 单线程运行时、Ratatui、Crossterm 和 D21 高亮器。用 TUI 的 `test_driver.rs` 封装脚本输入和 TestBackend，根包测试只传事件脚本和断言回调，复用原有清单和锁文件。生产依赖方向保持根包 → TUI → 既有领域层，TUI 不引用根 CLI 或 surfaces，core/state 不引入网络、UI、Tokio。
- 只用 Rust 重写和验收。禁入 Go 源码、模块、工具链、产物、运行环境或间接调用，包括传递依赖、脚本、生成器、fixture、CI、安装、打包和发布。上游测试仅说明行为，不运行、不采样、不作双端对照。禁止读取、导入或续写旧配置、会话、草案与缓存。不引入旧格式解析。默认 `~/.arbitrate`、项目 `.arbitrate`，保留显式 `SEEK_HOME`、`SEEK_*`、DeepSeek、公开协议和非 Go 资产，产品命令和示例统一为 `arbitrate`。冻结的 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 字节不变。
- M4 承接目标循环、编排、worktree、cron、唤醒与通知实装。M5 承接远程入口、keys、dream、语音等。M6 承接正式发布源、发布构建、eval 和存量 Go 归档清理。本计划不开放新的顶层参数或远端接口。

## 2. 跨层接线与顺序

Rust 路径缩写为 T = `crates/arbitrate-tui/src/`，A = `crates/arbitrate-agent/src/`，C = `src/cli/`。下列新增类型名可随实现调整，已有端口语义和验收行为保持稳定。

| 交接点 | 当前事实与本次改动 | 必须成立的条件 |
| --- | --- | --- |
| 入口 | C `mod.rs` 的 Run 路由进入 `headless.rs::run_with`。将 provider、storage、上下文、信任、writer、`SessionBuilder::start_detailed` 提成共享启动路径，在裸交互分支移除 stub，新增 C `tui_host.rs` | 空 prompt 检查仅在 headless。每次启动只建一次 runtime、工具与 hooks。交互通道先于工具注册，读输入、主题探测与 raw mode 严格串行 |
| UI | T `model.rs`、`msg.rs`、`update.rs`、`key_handler.rs`、`layout.rs`、`run.rs` 新增实际命令和模态状态 | 现有 `Host::intent` 同步返回 `Option<Msg>`，默认空实现。生产通过 `Startup` 的交互配置启用内建路由，在 `update` 和 `key_handler` 发出旧 Intent 前分派命令、选择器、帮助、模态输入及回调。未启用的嵌入替身保留 `Host::intent`，同一事件只走一条路径。纯更新只产生有类型的 effect，驱动负责 IO、回复和提交 |
| 宿主 | 根包实现 T `ports::{AgentHandle,Host,SubcommandRunner}`，复用 `TuiOptions`、`Runtime::new`、`LoopChannels::minimal`。在 ports 增加命令请求及异步返回端口，返回领域数据或可显示错误 | SessionWriter、已有 provider 凭据及终端句柄留在宿主。新输入的密钥仅暂存在专用输入状态与单次保存请求中。短同步调用直接返回，耗时部分通过 `BoxFuture`、受管任务和结果消息回到 `run::drive`，阻塞文件和 Git 工作隔离。命令失败可继续操作，勿用会终止驱动的 `Msg::Failed` 报一般错误 |
| 所有权 | 唯一的 `SessionRuntime` 放在宿主共享槽中，使用异步互斥和 `Option::take` 完成最终 shutdown。同步端口只短暂 `try_lock`，渲染所需状态读已发布快照。切换、预测写入等排他事务由异步宿主串行完成。切换在拿到排他权前阻止新提交，取消不依赖会话锁。渲染与取消不得等待排他事务 | 任务不可在 UI 线程阻塞等锁。无跨网络请求的 UI 借用、无跨 await 的同步锁。工具回调只依赖通道和取消信号。排他期间仍能重绘、响应取消。结束后再发布新快照。清理只消费 runtime 一次 |
| 异步边界 | 给会话相关任务附会话代次和请求序号，涉及历史再附轮次。用现有 `JoinSet`、子取消信号及关闭路径。全局发布检查和会话结果分开 | 取消旧查询并丢弃迟到结果。已开始的保存、替换和切会话事务须等确认，禁止丢弃 future 后猜测成功。输出用 `Block` 清理控制字符并经 `insert_before` 写入。关闭接收端后生产者能退出，释放资源前回收任务 |

**实施顺序**　阶段 WBS 的 D1 对应下文 D2，阶段 D2 对应 D3–D4，阶段 D3 对应 D1、D3–D7 和 §4，阶段 D4 对应 D5、D7–D8。先做 D1，再完成 D2–D4 的状态与端口测试。D5–D7 用真实宿主把命令接通，D8 替换入口并验证退出。最后执行 E1–E3。每项先写能暴露缺口的 Rust 用例，再接实现并复跑。下文用例组名为拟新增或扩展的测试目标，已有回归不得删除。实施时在文末单独追加实际用例及结果，保留冻结正文。

## 3. 批 D 实施任务与验收

### D1 · 交互事件与命令入口

- [ ] T 新增 `commands.rs`、`menu.rs`，接入 `lib.rs`。按 `commands.go::allCommands/dispatchCommand` 建一张有序描述表，含规范名、别名、用法、说明、选择器和处理器。驱动 `Startup.commands`、帮助和分发，避免三个名单漂移。沿用 `Deferred` 等待预测写入确认。修正 `key_handler::submit` 只识别已注册项的路径，未知斜杠命令在本地提示并消费，普通文本不误判。
- [ ] 用 `filepicker::CommandMenu` 接通输入空格、Tab、方向键、Enter、Esc 和退格。裸斜杠接受高亮，精确名称与别名优先，部分匹配先补最长公共前缀，再次 Tab 接受高亮，零匹配给反馈。二级选择器按目的区分直接执行和仅回填。技能名优先于动词，回填保留尾空格，进入任务正文或删掉前缀即关闭。覆盖 CJK、窄屏、重绑与粘贴。
- [ ] 将 `Target` 的显示行和有状态输入接通。沿用 Help → Approval → Batch → Single → Memory → Skill → Secret → Picker → Branch → Chat 优先级，每个事件只消费一次。模态期间保留聊天草稿，迟到剪贴板结果不能跨焦点插入。流结束、排队、建议回复不得抢占模态。新增任务需覆盖关闭通道、超时与过期回复。为 `Jobs::stop` 补齐新增任务取消。`ObserveResult` 通过可关闭接收分支或独立转发器传入，退出时主动取消并回收，不能让 `JoinSet` 等待由后续 runtime.shutdown 才释放的发送端。
- [ ] Rust `commands`、`interaction`、`inline_loop` 以独立预期表遍历 §4 全部名称及别名、错误参数、空闲和流式输入，断言命令不误发请求。对照 `update_menu.go`、`update_test.go`、`view_test.go`、`streamend_test.go`，包括 `/skill use <prefix>` 与 `/memory`、`/hooks` 二级菜单。

### D2 · 权限、问答与 Plan

- [ ] T 新增 `modal.rs`。使用 `elm::Pending*` 和 `loop_driver::{ChannelApprovalAdapter,ChannelSingleAskAdapter,ChannelBatchAskAdapter}`，三条容量 4 的请求通道和逐请求 oneshot，复用同一 `TurnCancelSlot`。发送受阻、等回复、断连、关窗与退出均能结束。回复消费后恢复焦点，清除已关闭的请求，不能覆盖下一份待答请求。
- [ ] 审批渲染操作、路径、风险、diff 统计和着色窗口。j/k 有界滚动不答复。y 或 Enter 单次允许，a 仅授权本会话同种操作，n/Esc 拒绝，Ctrl+C 先拒绝再退出。真实 Policy 验证一次许可不留存，同类许可不放开其他动作。按 `approval_test.go` 验短 diff 无滚动标记，长 diff 滚动时窗口等高。`set_pref`、`set_workflow` 会清空本会话许可，切到新 ID 后同种操作也必须重新授权。
- [ ] 单题支持单选、多选和自由文本。方向移动，Space 切换，Enter 无勾选取光标项，多选按选项原顺序输出 ID。Other 与选项互斥，文本去首尾空白、空值不提交，Esc 从编辑回选择，顶层取消。批量垂直展示主题、进度和已答摘要，单题批次紧凑显示。每题后立即更新本批 `BatchProgress`，重置光标与编辑状态，Esc/Ctrl+C 中途取消保留此前答案，当前和剩余题填取消，恰好返回原题数。
- [ ] 单问与批量当前题共用 `QuestionOption.preview`。按 `view.go::truncatePreview` 和 `docs/prd/archive/feature-askuser-v2.md` §5.3，宽度 ≥100 左右分栏，窄窗在选项下方内联。仅真实选项有非空预览才显示，Other 隐藏。预处理保留最多 12 行、每行 80 个 Unicode 标量，任一超限只加一次 `[truncated]`，实际排版按可用格宽和字素裁切。Rust `modal` 覆盖 99/100 列切换、空值、CJK、超限与换项清除，映射 `update_batch_test.go` 的 TruncatePreview 和 RenderUserQuestion。
- [ ] 接 `A/plan_bridge.rs` 与 T `agent_stream.rs`。恢复和更新步骤列表的四态、活动索引和完成数，步骤变更不刷历史。propose 的逐调用批准与逐步骤批准均进入 Execute，只有后者在活动步骤中可预批准。调整反馈回 Analyze，取消退回 Ask 并清空列表。两种批准共用事件，依据实际选择呈现，不把所有批准误报为逐调用。沿用已有桥的权限转换，勿在 UI 重放。中断、步骤结束、模式切换和新会话撤销临时授权。
- [ ] Rust `modal`、`runtime`、`session_runtime` 覆盖上述路径、满通道取消、并发两批无串答、非首项、半途取消、恢复步骤及审批后下一次真实工具判定。依据 `update_modal.go`、`view.go`、`approval_test.go`、`update_batch_test.go`、`plan_render_test.go`、`mode_test.go`、`update_test.go` 的 PlanProposal 场景和 `docs/prd/feature-plan-mode.md`。

### D3 · 设置、帮助与模型选择

- [ ] 在 T `menu.rs`、`modal.rs` 和根宿主接 §4 的帮助、语言、诊断、模型、effort 与模式命令。帮助按主题生成行。调整 `key_handler.rs` 中 Help 遇键先移除面板的分支，按 M3.4 先处理滚动键并限制偏移，普通非滚动按键关闭且不传给编辑器，重绑中断仍退出。短窗口、resize 和双主题覆盖截断与清屏。
- [ ] 内联 setup 选择 deepseek、anthropic、openai、gemini，优先当前项。进入独立遮罩输入，支持粘贴、删除和清空。Esc 或空值不保存。Enter 重新读配置、按现有权限原子保存所选 key，默认 provider 仅在空时补齐，保留无关字段，加载失败不覆盖，报告重启生效。这里不调用 stdio 向导或 ping。禁止把密钥写入聊天、历史、按键日志、错误、调试输出和快照。退出时清空敏感内容。
- [ ] C `catalog.rs` 当前 `Refresh::start` 消费 `catalog_key`。给手动刷新保留独立可用的客户端和凭据，选择器读取最新 `Catalogue` 快照。后台和手动刷新共用禁用、缓存与取消策略，手动 20 秒，失败保留原目录，不能将密钥交给 UI。协议字段和模型可见文本不随 `/lang` 改写。
- [ ] Rust `commands`、`modal`、`cli_tui` 覆盖非法值、交互取消、配置损坏和写失败、切换后的下一请求与重启读回。依据 `commands.go:181–1041`、`help_test.go`、`guards_test.go`、`streamend_test.go`、`commands_test.go`、`docs/prd/feature-i18n.md`。显式配置写入按 M3 §1.6 单列用例，自动启动路径不得代为写入。

### D4 · 手动提炼和记忆通知

- [ ] 新增 T `distill_modal.rs`、`observe.rs`。按 `commands.go::cmdDistill` 先解析可选 `--dry-run`，拒绝未知参数。流式、无可写项目记忆、无 DeepSeek 记忆提炼能力、含系统消息在内历史数不超过 2 时给出具体提示。即使无盘时加载了只读项目，也不能据此开放手动提炼。捕获当前历史、项目、技能集与会话 ID，切换后旧结果不得写入新会话。
- [ ] 真实模式并行运行 A `distill::Distiller` 和 `skilldistill::Distiller`，各 90 秒。技能能力缺失或 L0 未通过仍执行记忆提炼。技能复用 Plan 3 的机械门、形状校验、逐条证据核验和 L2 新颖性判定。先到先审，另一组排队，关闭后衔接，空集、单侧失败、超时、退出均不阻塞另一组。自动 L3、L4 只归共享 AutoHook。
- [ ] 记忆 y 保存、n 丢弃、e 编辑正文、q 退出。Enter 保存编辑，空编辑丢弃，Esc 退回审阅。以名称、tagline 和正文查最近技能，达到拒绝阈值给双存警告，仍由用户决定。技能仅 y/n/q，确认后写可解析的 `DraftStore` 草案，绝不安装。按 `distill_skill.go::saveSkillDraft` 读回 sidecar，断言 reviewable、recurrence 1、project、当前会话与项目来源、Unix 秒时间、证据、生成模型与 `PROMPT_REV`、L2 PASS 或 GREY 及具体原因。审阅中 Esc、Ctrl+C 等同 q，Enter 与未知键不得默认同意。界面显示记忆名称、摘要和内容，技能显示证据、门控结果和草案，写失败提示并计丢弃，继续下一项。显示保存、丢弃和未审数量，退出保留已存结果。
- [ ] dry-run 仅跑技能 L0–L2，报告各层数量、拒绝原因及候选描述、证据和 L2 判定。按 `distill_skill.go:410–428`，预览和正式 y 保存共用 `skilldistill::render_skill_md` 在内存中渲染并解析。失败标明无法生成草案且不展示无效正文，成功预览正文前 20 行，超长标出省略行数。无记忆请求、审阅框、草案、周期或统计写入。用相同候选对照预览与实际保存，覆盖无技能能力、伪造证据、全拒、超长及受控渲染失败。
- [ ] 将 `MemoryHookOptions::observe_results` 接到可关闭通道。对照 `internal/memory/hook.go:674–715` 与 `observe.go`，仅 `ObserveOutcome::Saved` 弱提示已保存。Confirmed 表示同名记录已由用户确认，显示未覆盖及使用 `memory_remember` 更新的错误提示。WriteError 报写入错误。模型过滤拒绝、网络错误和超时静默。复用 `crates/arbitrate-agent/tests/memory_hook.rs` 并在 TUI 断言已确认和过滤期间才确认两种情况均保留原文，无保存成功通知。
- [ ] Rust `distill_modal`、`cli_tui` 以可控客户端交换到达顺序、模拟失败，读回项目与草案并比较 dry-run 前后树。依据 `distill.go`、`distill_skill.go`、`observe.go`、`distill_test.go`、`distill_skill_test.go`、`distill_skill_dryrun_test.go` 和 `docs/prd/feature-skill-distill.md`。

### D5 · 真实 Agent、会话与附件

- [ ] C `tui_host.rs` 适配 `A/session.rs`，先用真实 SessionBuilder 和临时 Store 驱动。显式提供 ID、turn_version、历史、turns/tool_calls、恢复标志、当前 Plan 步骤与索引、用量和模型。必要时在 A 增加只读快照访问器并扩展 T `Startup`，同步更新字面量构造者。显式零值优先于按历史推算。新建、恢复、子会话分别验收。
- [ ] 由 `AgentHandle` 转发 prompt、附件、消息、设置、取消、等待与预测写回。通道关闭后先 `wait_idle` 再发下一轮。Agent 的设置函数要求 idle，流式修改模型和 effort 时记录下一轮值，排队或 steer 重提前兑现，失败显示并对齐真实值。模式变更立即更新 Policy 和撤销授权，在安全点同步 mode label，保持原系统前缀。必须在 `Msg::Idle` 触发下一次 `Prepare` 前应用待生效设置，错误不得继续按错误模型发请求。Tracker 用已锁定费用，切模型不重算历史。核对切换后未继续聊天直接退出的元数据保存，当前 `shutdown` 只收尾，由 A 在交互退出前提供窄接口复用 `sync_parent_before_switch` 的元数据同步。仅对有变更且可保存的当前会话调用，跳过无盘和失败账本，报错仍须 shutdown。
- [ ] `Host::prediction` 从 `history_snapshot` 生成 `Prediction::detached`，释放锁后请求。用会话、轮次和编辑状态过滤，只调一次 `record_prediction`，不再手调 attach。建议计算慢时新输入仍可发出，写入已开始则取消后等确认再提交、切换或退出。
- [ ] `/new` → `reset_for_new`，`/branch` → `fork_session`，`/compact` → `compact_session`（60 秒发取消信号，等事务结束）。传入按新 ID 构造的 checkpoint 工厂。只在成功后切活动身份、技能与检查点并发 UI 切换消息。现有 `Deferred::Switch` 会重建整个 Model，需区分新建与分支/压缩，按 §4 保留会话内回忆和终端状态。失败不清屏、不提前放父锁、不遗留子锁。当前 `fork_session` 与 `apply_compact_summary` 没有新建 Policy，成功切换才清旧会话的 kind 和 pre_approved 授权，不影响父会话失败重试。D08 的锁文件保留，复开验证锁的持有和释放。
- [ ] `Host::expand_images` 复用 C `vision.rs`，补显式 `Submission.images` 区间和带空格路径，区分键入引用和剪贴板占位，防重复吞字。为 A `fileroute::Router` 提供可克隆快照，短锁取出后再异步 `route` 展开文件，走 `prompt_files`。支持切模型、普通文件、图片、PDF、大小限制、缺失、取消和不支持时的行内说明。按触发方式接 T `clipimage` 图片及文本回退。无盘图片内联、临时抓图，禁写项目资产。
- [ ] Rust `session_runtime`、`tui_session`、`cli_tui`、`suggestions` 覆盖上述时序及摘要失败、父保存失败、子创建失败、旧预测迟到和恢复重放。依据 `commands.go::cmdNew/cmdBranch/cmdCompact`、`update_agent.go`、`persist_test.go`、`expandfiles_test.go`、`imgpaste_test.go`、`cmd/seek/{main,visioninput,fileresolve}_test.go` 和 M3 §3.3。

### D6 · 评审、缓冲命令与检查点

- [ ] T 增加 `review.rs` 解析 §4 的参数和构造内置 `assets/builtin-skills/code-review.md` 调用提示。根宿主执行限时 Git 查询，不走 shell 拼接。选择器只在有变动时提供工作树，随后是排序且排除当前分支的本地分支，最后允许手输。选择及手输保持 effort、fix、comment。手输空值提示，无论当前是否流式，Esc 仅退出分支编辑且不取消正常流。非仓库走目录评审，当前分支走工作树，无变动退回目录。未知分支或空分支差异提示错误，不提交。
- [ ] 工作树收集 porcelain 状态和对 HEAD 的 stat，必要时回退 cached。命名分支拒绝前导短横线，取 `target...HEAD` 的 diff 和独立 stat。选择器 2 秒、当前分支查询 5 秒、各差异查询 10 秒。去空白后 15,000 字节以内附完整差异，超出仅附统计与提示。测试 Unicode 边界、超时和取消。默认只读，`--fix` 要求 propose 获批，`--comment` 按 M3.4 预检 gh 可用与认证，不可用退回对话内评审。命令本身不直接改文件或发评论，测试隔离 Git 配置并用 gh 替身。
- [ ] 根宿主将 C `subcommands::run_captured` 三元组映射成 `CapturedOutput`。按空白切参数，逐段收尾换行，依次提交 stdout、弱化 stderr、错误。支持空输出、非 UTF-8 输入转换、失败恢复。检查点四命令直接取 `SessionRuntime::checkpoint()`，按 M3.4 和现有 Manager 实现，不能通过全局最近会话或另开 writer 绕行。
- [ ] Rust `review`、`commands`、`cli_tui`、`cli_subcommands_buffered`、`cli_checkpoint` 覆盖 §4，包括流中触发 steer、Git 临时仓库、部分成功和进程 stdio 零泄漏。依据 `commands.go:1054–1772,2113–2243`、`commands_test.go`、`update_test.go`、`streamend_test.go` 及 `docs/prd/archive/{feature-code-review,feature-checkpoint}.md`。

### D7 · 升级检查与后续阶段接口

- [ ] T 新增 `upgradecheck.rs`、`m4_slots.rs`。根宿主用 `Upgrader::new(no_save)` 为显式命令注入 `UpgradeService`，启动探测委托同一实例的 `probe_on_start`。现有 trait 没有该方法，由宿主为启动任务提供独立适配，避免再造缓存规则。异步返回较新 tag 到 `Status.upgrade`，清除已过期提示。禁用、开发版、未配置和无更新时安静跳过。按源绑定 24h 缓存，较新 tag 在有效期内离线重放，过期按 8 秒预算探测，网络错误静默，遵守 `SEEK_NO_UPGRADE_CHECK` 与无盘禁写。
- [ ] `/upgrade` 显示开始、进度和唯一终态，沿用根包超时、取消与原子替换，测试不得替换真实安装。根包集成测试通过可注入的服务及启动探测替身驱动，私有的 `cfg(test)` 传输和目标路径只在根库单测使用。M4 注入用现有 `M4Slots::default()`，三个命令显式降级，徽章、唤醒与通知无实际任务。Rust `commands`、`cli_upgrade`、`cli_tui` 断言启动探测不阻塞输入和切会话、缓存切源、重复请求及失败。依据 `upgradecheck.go`、`upgradecheck_test.go`、`commands_test.go`、`goal.go`、`goal_test.go`、`subagent_wake.go` 与 M3 §3.1、§3.3。

### D8 · 根 CLI 正式接通与退出

- [ ] C `mod.rs`、`headless.rs`、`help.rs`、`tui_host.rs` 接 §2。保留已有预分发、互斥校验、快捷入口、位置车道、主题校验、帮助流和退出码。JSON、非空 prompt 或 stdin 非 TTY 继续 headless。`help::usage` 首行写明默认交互与三种打印入口，CLI 契约测试断言帮助与错误输出流。交互按 `setup::needed` 门控，无盘、显式 provider、已有 key、坏配置跳过向导。向导后调用 `maybe_windows_path_prompt` 并重新读取配置，禁止用启动前快照覆盖新 key 或 PATH 标记。缺密钥给现有 provider 错误，成功才装配会话。
- [ ] 恢复遵守 `storage` 与 `resume` 规则，检查显式模型、继承的模式与 effort、Plan 恢复、无历史、未知工具和锁冲突。区分启动时的项目信任和运行时的工具审批。按 `C/headless.rs` 与 D12，仅 `tty && !flags.json && !flags.no_save` 允许在 raw mode 前分别询问项目 hooks 与 MCP，预览、摘要与解析使用同一缓冲区。有 TTY 的 `-p` 仍走此信任门控，工具权限继续按 headless 的 Deny/Yolo。非 TTY、JSON 或无盘沿用已有信任记录，不弹授权。交互非 Yolo 用 Ask，Plan 保留 workflow，启用 `askuser::Mode::Ask`。向 builder 的 policy、ask_user 与 memory 注入 D2、D4 回调。只走原有 AutoHook 注册路径。读键位和语言，填充 T `Runtime.protected_dirs` 与 `Startup`。按显式主题和 `SEEK_STYLE` 解析，auto 仅在双 TTY、支持探测的平台发送有界 OSC 11。非 TTY、Windows CONIN$ 不发探针，超时回退 dark。恢复历史只在进入 raw mode 前按实际宽度输出一次。生产调用 `arbitrate_tui::run`，复用主题探测、回放、输入线程、退出统计与恢复命令。
- [ ] 只安装一套信号监听。交互用独立于 headless 的退出处理，复用 C `drive_signals` 独立监听线程和 T 的全局恢复协调器。`loop_driver::run_signal_coordinator` 的空消息固定返回 130，生产须保留信号种类，不并行启动两个协调器。Unix SIGINT/SIGTERM、Windows Ctrl+C 第一次通知根取消，二次强退先 `terminal::restore_terminal_best_effort()` 再按 130/143 退出。验证 panic hook、raw guard、光标及粘贴模式恢复。区分终端按键 Ctrl+C 和外部信号。
- [ ] 正常退出、首次取消、输入断连、进入终端失败及绘制异常均取消和排空事件，释放回调、读线程和受管任务，终端恢复后输出诊断，消费 `SessionRuntime::shutdown().await` 一次，结束目录刷新并回收 MCP、LSP、bgjob、hooks 和 writer。退出时注意不要因等待已关闭通道或保留宿主引用而死锁。强退只承诺尽力恢复终端。
- [ ] 更新 `tests/m2_headless.rs` 中原 stub 门控断言和 `tests/support/host.rs`。给共享启动函数注入生产/测试启动器，测试以 `run::run_with`、TestBackend、脚本输入和回环服务走真实 builder 与命令链，不能仅伪造 TTY 后读真实控制台。Windows 注入 PATH backend，避免读写宿主注册表。只在测试进程解释 `TEST_*` 变量。沿用 `cli_session_nosave::project_trust_is_separate_per_domain_and_requires_interactive_text` 的 TTY 加 `-p` 正例和三种不询问反例。保留坏配置原字节，分别断言无 key 且跳过向导时返回 1、有 key 时可进出测试终端、向导保存后以新配置进入交互。首启六个选项与 D3 内联四个选项独立，DeepSeek ping 必须注入替身。验裸启动及 `-resume`、`-continue`、`-plan`、`-yolo`、`-no-save`、`-theme`、`-model`、`-provider`，正常退出 0、启动错误 1、未知工具 2。独立进程覆盖 `cli_tui`、`cli_contract`、`cli_plan_resume`、`cli_json_ndjson` 和信号顺序，按 `cmd/seek/main.go:1009–1100,2310–2627`、`cmd/seek/{main,setup,pathprompt,tools_flag,hooks_trust}_test.go`、`run.go` 和 CLI 审计核对。

## 4. 命令验收表

按 `commands.go::allCommands` 顺序列出 29 个规范名，别名不重复计数。每行均由 D1 的 `commands` 表驱动测试覆盖，任务列补充实际交互或 IO 验收。流式期间直接处理本地命令，标记「闲」的操作在提交准备、启动或流未完全结束时提示等待，不进入模态或发起副作用。普通提交、打断重提、退出和预测回写沿用 D5 的顺序。

| # | 命令 | 任务 | 输入与可观察结果 |
| --- | --- | --- | --- |
| 01 | `/help`、`/?` | D3 | 空参选 all、commands、keys、about。带参打开对应浮层，未知主题回退命令和键位 |
| 02 | `/keys` | D3 | 与帮助 keys 同源，用当前 KeyMap 快照显示用户覆盖 |
| 03 | `/clear`、`/new` | D5 闲 | 保存旧会话，成功后新建无父 ID 会话，清屏并清空回忆、费用、计数与旧计划。技能热载，项目指令沿用启动快照。无盘只重置内存 |
| 04 | `/model` | D3、D5 | 优先当前项。按 knownModelsForProvider 的 ID 和顺序，DeepSeek 只列 deepseek-flash，自由 ID 仍可用。OpenCode 优先实时目录再用编译表，无列表提示手填。refresh 只刷新支持的目录 |
| 05 | `/exit`、`/quit`、`/q` | D8 | 统一退出和统计，持久化会话输出当前 ID 的恢复命令，无盘无恢复提示 |
| 06 | `/effort` | D3、D5 | 选择或输入 off、high、max，none 同 off 清空覆盖，非法级别报错。核对 DeepSeek 下次请求及恢复值，不给其他车道注入专属字段 |
| 07 | `/yolo` | D2、D5 | 开启退出 Plan，关闭回 Ask，权限、状态栏和提示同步 |
| 08 | `/plan` | D2、D5 | 开启退出 Yolo 并进入 Analyze，退出清步骤、活动索引与预批准，和 Shift+Tab 共用模式转换 |
| 09 | `/goal` | D7 | 无参和 clear 显示无活跃目标，设条件提示 M4 未提供 |
| 10 | `/review` | D6 | quick 简写，整段参数为分支名，含同名 effort 的分支，无参选范围 |
| 11 | `/code-review` | D6 | 默认 quick。low/medium → quick，high/max → thorough。支持 --fix、--comment 和一个分支，拒绝重复级别、第二分支和未知长选项 |
| 12 | `/branch` | D5 闲 | 持久化先保存父，再持新锁保存完整副本并关联父 ID，子计数归零，保留会话回忆。无盘拒绝 |
| 13 | `/compact` | D5 闲 | 历史数 ≤2 跳过。保存完整父历史，子只留系统上下文、用户摘要和助手确认，父关联与子计数同分支。记摘要用量再 seal，保留锁定费用、清旧 ctx%。无盘仅更新内存 |
| 14 | `/distill` | D4 闲 | 普通双审阅，--dry-run 仅技能预览，复用保存时的内存渲染校验，无盘两种均拒绝 |
| 15 | `/skill` | D1、D6 | 选择技能名先回填 `/skill use <name> ` 等待继续输入。提交裸名立即生成使用技能的请求，有任务则包入任务。流中走 steer。缺名称、无技能或未知名给提示，未知名列出可用项。其余含 drafts 走缓冲 CLI |
| 16 | `/skills` | D5、D6 | 列当前已加载技能及来源。--used 在无盘时提示需要已保存会话，不用临时 ID 查统计。有盘按当前 ID 聚合次数、最后使用时间，次数降序同数按名称，区分未调用与读取错误 |
| 17 | `/memory` | D6 | list、show、search、archive 二级菜单与缓冲 CLI 同参，保留帮助和错误 |
| 18 | `/hooks` | D6 | 默认 list，支持 check、trust、audit。测试已授权与拒绝，避免把 trust 写入当成自动启动动作 |
| 19 | `/steer`、`/s` | D5 | 有文本空闲直发，流中取消、排空再发。无参提升排队消息，区分无队列和正在打断 |
| 20 | `/setup` | D3 闲 | 先选 provider 再输 key。Esc、空值、失败均不把后续聊天变成密钥 |
| 21 | `/lang` | D3 | 无参报当前语言。按 i18n 规范化 en/zh，即时更新视图再持久化，写失败提示。重启时 SEEK_LANG 优先，模型文本及状态栏协议不变 |
| 22 | `/diagnose` | D3 | 按 cmdDiagnose 生成可复制的报告，含版本、OS/架构、provider、模型、模式及子态、主题、默认及已配置 provider 名称（排序）、cwd 和敏感路径提醒。持久化列 ID、轮次、工具数和创建时间，无盘标明临时会话。不得输出密钥 |
| 23 | `/upgrade` | D7 闲 | --force/-force、--dry-run/-dry-run 可组合，未知标记拒绝。区分最新、仅校验、已替换需重启及失败 |
| 24 | `/checkpoints` | D6 | 当前会话 list_git_checkpoints，覆盖空表、记录、读取失败。本行和 27–29 均在无管理器时明确提示 |
| 25 | `/agents` | D7 | 空参、--all 和 types 均给明确 M4 提示 |
| 26 | `/worktrees` | D7 | 无提供者不扫描、不更改目录，提示 M4 |
| 27 | `/restore` | D6 | 默认 last，接受 latest 或正整数和 --force/-f。脏树未强制拒绝，成功报轮次与文件数，HEAD 不动 |
| 28 | `/undo` | D6 | 最近一项或指定路径，外部变更保护与 --force/-f，展示实际完成项、空栈或失败 |
| 29 | `/redo` | D6 | 同样支持路径与强制标记。验证新写入截断重做栈和冲突保护 |

**易混淆的依据**　技能菜单待输入和已提交的命令分两步验收。M3.4 的待填任务对应 `update_test.go` 的补全尾空格，实际提交按 `cmdSkillUse` 与 `TestCmdSkillUse_BareNameFiresImmediately`，不用注册表的过时说明给下一条普通聊天附加隐藏状态。帮助滚动键和 gh 预检按 M3.4 明文落实，保留 `help_test.go` 的普通键关闭和 `codeReviewPrompt` 的评论不可用降级。M4 行按 M3 §4 做占位。CLI 子命令参数依现有 Rust 契约，禁止为了兼容上游旧数据增加导入路径。

## 5. M3.5 阶段验收

### E1 · 跨层离线回归

- [ ] 新增根 `tests/cli_tui.rs`、`tests/tui_session.rs`。用脚本终端、Rust 回环 HTTP、临时 Git 仓库、受控时钟与取消屏障覆盖 D1–D8。通过发送请求、读取实际文件和再次取得 writer 验证副作用，禁止用截图字符串代替权限、落盘或资源回收。超时只作死锁保护。隔离进程环境，避免修改测试进程全局 cwd、PATH、注册表或真实用户配置。
- [ ] 无盘分别从三目录缺失与已有数据启动。比较 `$SEEK_HOME`、`SEEK_SESSIONS_DIR`、`<canonical_project>/.arbitrate` 完整目录树及字节，缺失时仍为 None。预存匹配授权与只读项目，断言受信 hooks、MCP 与 OpenCode 刷新确实执行，未授权项目不启动。驱动可用测试发布源探测、临时抓图、附件、键位日志保护、预测、自动提炼开关开启、new、内存 compact、拒绝 branch、检查点和两种 distill。用独立 DeepSeek 与 OpenCode 场景验证，不以 provider 不匹配或缓存命中替代正例。旧目录放诱饵，断言不参与当前配置与历史，树不变。
- [ ] 另测有盘下自动提炼默认关闭、到期一次、L3 拦截、L4 独立会话累计、派生会话排除、未直接安装及 `arbitrate skill drafts show` 相似度与 diff。复用 `cli_skilldistill` 的独立根历史和前台子会话隔离，比较 TUI 与 headless 同一注册入口。Windows PATH 用内存 backend 重跑 M3.1 六分支、无盘跳过与 UNC、Unicode 回归。
- [ ] 重跑 TUI 全包。人工审阅 40/80/120 宽 × 深浅双主题快照，补审批、批量问答、Plan、帮助与提炼的可见行及 resize 断言。按 D21 检查 CJK、代码与 diff、推理折叠、浅色 muted 对比度、零溢出和残留。重验 Inline 原生滚动、无备用屏/鼠标捕获/尾部空行、长流围栏分块、回放同构、状态栏宽度、切模型成本和压缩清零。重验键位加载/重载与保留键、输入回忆、粘贴折叠、5,000 路径上限、建议过期、WT IME、conhost 49/50 ms 边界及环境覆盖、空粘贴和 Ctrl+V 抓图、PowerShell 路径只走 SEEK_CLIPIMAGE_OUT。

### E2 · 原生可执行文件升级

- [ ] 复用 `src/upgrade/tests.rs::mock_release`、`Github::local`、测试专用 target 和 `cli::upgrade::run_with_io`。覆盖六个目标的精确归档名、完整 checksums 条目、SHA-256、包内唯一预期文件名、128 MiB 上限、认证与跨主机重定向、超时取消、权限不足和替换失败。未配置、禁用源 `whyiyhw/seek`（含大小写变体）、缺资产、错误校验必须失败，`--force` 只豁免 dev。发布身份仍从 `RELEASE-CHANNEL.json` 编译，禁止为测试开放生产 URL 覆写。
- [ ] 增加根库 `upgrade::tests::native_release_roundtrip`。用 Rust 测试在临时目录构造两版原生 `arbitrate`。将构建所需 Rust 源、清单、锁、构建脚本和非 Go 资产复制到隔离工作区，排除用户数据、Git、target 和上游归档。第一版取当前 0.1.0，第二版只在副本根 `[package]` 将 `version.workspace = true` 换成 `version = "1.2.3"`，仅同步锁内 `arbitrate` 本地包版本。保留 `[workspace.package]` 及各成员版本。两次使用独立于外层测试的临时 target，复用依赖缓存，设置 `CARGO_PROFILE_DEV_DEBUG=0` 并用 `cargo build --locked --offline --bin arbitrate` 关闭调试信息以满足体积限制。第一版构建完先复制到独立安装目录作升级目标，第二版只作为待打包字节。测试必须显式把 `service.target` 设为该临时目标并校验路径归属，不更改真实仓库、运行中的测试程序或安装目录。
- [ ] 在当前平台先运行旧版 `-version` 核对 `arbitrate 0.1.0`。沿用 `mock_release` 的 `release: true` 和本机目标，回环 Release 返回新版归档。用 `Request::from_flags` 和 `run_with_io` 验证 `-upgrade-dry-run`、`-upgrade` 两次请求。dry-run 后旧字节不变，真实执行相同 Upgrader 后核对新字节、权限与同路径 `-version` 为 `arbitrate 1.2.3`。POSIX 检查同目录替换。Windows 核对 `.old` 为旧字节，再走普通启动清理，版本快捷入口本身跳过清理。失败注入保留可运行旧版。与六目标选包模拟分别记录。
- [ ] Windows 原生 CI 必须验证运行中的旧副本。以隔离的 `-provider compatible -base-url <回环地址> -model local -no-save -p ping` 启动旧版，Rust 模型替身收到请求后暂缓回复。确认旧进程仍在运行，再由测试宿主对该副本执行上述替换，核对旧进程仍存活。随后释放请求、等待旧进程退出，核验 `.old` 和新版本，再以新版向回环服务完成一次普通 `-p` 请求，断言成功退出且仅对应 `.old` 已清理。设置超时，失败也要释放屏障并回收进程。禁止用管道伪装交互 TTY 或固定睡眠判断就绪。

### E3 · 运行与签收

阶段实现时按下列顺序运行。TUI 新目标在对应任务中创建，`native_release_roundtrip` 标为 `#[ignore]`，由下列精确命令单独执行。实施时同步修改 `.github/workflows/ci.yml`，按 M3 §5 在 Windows 原生 job 的工作区测试后显式执行同一命令，核验恰好一项通过，零匹配不得计为通过。测试期望从规范与 §3–§5 的场景推导，变更快照须人工逐项审阅。

```sh
cargo test --locked -p arbitrate-tui --test commands --test modal --test distill_modal --test review -- -q
cargo test --locked -p arbitrate-tui -- -q
cargo test --locked -p arbitrate-agent --test session_runtime --test memory_hook -- -q
cargo test --locked -p arbitrate-core --test pathop -- -q
cargo test --locked -p arbitrate --test cli_tui --test tui_session --test m2_headless --test cli_contract --test cli_json_ndjson --test cli_plan_resume -- -q
cargo test --locked -p arbitrate --test cli_session_nosave --test cli_skilldistill --test cli_skill --test cli_subcommands_buffered --test cli_checkpoint --test cli_pathprompt --test cli_upgrade -- -q
cargo test --locked -p arbitrate --lib upgrade:: -- -q
cargo test --locked -p arbitrate --lib upgrade::tests::native_release_roundtrip -- --ignored --exact
cargo test --workspace --locked --test dependency_graph -- -q
cargo test --workspace --locked --all-features --test dependency_graph -- -q
cargo fmt --check --all
cargo check --workspace --locked
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
git diff --check
```

- [ ] 对直接变动及传递影响复核零 Go、旧目录隔离、产品名称、冻结资产、依赖图和锁文件。按 [CI](../../../.github/workflows/ci.yml) 核对同一实现 SHA 的三平台原生结果。Linux 含 cargo-deny、musl 交叉检查与构建，readelf 无 PT_INTERP/DT_NEEDED、版本、未配置源升级试运行和 Inline Spike 冒烟。Windows 含原生 workspace 构建和 E2 运行中替换、重启与清理，归档记录该步骤结果。交叉检查、自动测试、在线门控与真机结果分别记账。
- [ ] 真实终端逐项记录 OS、架构、终端、构建 SHA、操作、预期与实测结果。用专用测试目录和可替换副本。未执行标待验，保留阻塞与复测条件，全部完成前不宣称 M3 已签收。

| 环境 | 必验操作与通过条件 |
| --- | --- |
| macOS Terminal.app / iTerm2 | 原生滚动、划词复制可用，中文与代码块缩放无错位，Ctrl+V 截图和自定义键位可用 |
| Linux | musl 静态产物进入交互，Ctrl+C 后终端正常，wl-paste/xclip 逐级降级。验证 -upgrade-dry-run 当前未配置源的失败结果，并用 E2 回环源另验成功试运行、不替换 |
| Windows Terminal / legacy conhost | 依本地上游 `docs/guide-windows.md` 验 WT 中文 IME 回车发送、空粘贴取图、旧控制台 50 ms 守卫与覆盖。隔离用户首次 PATH 提示仅一次，实测旧副本升级、.old 和重启清理。未配置正式源时用 E2 的回环服务和测试宿主驱动 `-upgrade` 对应请求，在真实终端核验旧副本退出、新版普通重启与清理。单列手测证据，注明驱动方式 |

实施后在本计划追加「上游锚点 → Rust 文件与用例 → 平台和结果 → 偏差依据及负责阶段」。按 [代码评审](../../workflows/code-review.md) 和仓库集成流程核对实现。跨层变化在同一 PR 更新 M3 §3 等权威契约。实现 SHA 三平台通过后更新迁移表、补记 Plan 4 签收，`docs/archive/m3-plan5-tui-integration/README.md` 引用计划和覆盖记录，登记 CI 与手测证据。里程碑签收时再更新进度汇总和延后清单。

## Review Status

- **状态**　已通过（已冻结）。计划正文第 1–175 行，末行含 LF，SHA-256 为 `c0030022123fccd020c6ca3946afad29689b543ea5bc63f63c0cbbc13836bef6`。核对时排除后续评审与实施记录，任务勾选还原为未勾选。
- **本次阶段与预算**　2026-12-20 首次完整评审 2/3 轮，首次增量评审 0/2 轮。本次按用户明确要求再次完整评审，完成 2/3 轮，未进入增量评审。
- **评审基线**　Rust `265ae1fd015bae2a47df01079ee797aeeef3868d`，§1 的总纲、阶段契约和专项约束。本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`，对应 `cmd/seek`、`internal/tui`、`internal/memory/hook.go`、同包测试及 `docs/prd`、`docs/guide-windows.md`。
- **覆盖及复核**　已完成。§2 对应阶段 WBS，§3 各任务末列出源码与测试锚点，§4 的 29 个规范命令和 5 个别名与锁定注册表同序一致，§5 对应 M3.5 及实际验收入口。已静态复核功能、状态转换、异常取消、接口依赖、实施顺序、测试与交付边界、零 Go、数据隔离和品牌。差异依据及 M4–M6 归属见 §1、§4。核对 10 个相对链接、46 个本地上游文件路径，明确 6 个新增测试目标。
- **已解决 P1-01**　首稿遗漏问答选项预览。D2、E1 已根据 `view.go` 与 `update_batch_test.go` 补齐宽窄切换、截断和隐藏条件，复核 Rust `QuestionOption.preview` 可承载。
- **已解决 P1-02**　切换会话时授权和异步结果可能沿用，退出可能等待仍由宿主持有的观察通道。§2、D1、D2、D5、D8 明确切换成功后清授权、旧结果失效、写回确认、主动关闭接收和单次 shutdown。已核对 `session.rs`、`permission.rs`、`run.rs`、`loop_driver.rs` 的实际边界。
- **已解决 P1-03**　原入口测试依赖占位错误，升级替身只验证替换字节。D7–D8、E1–E3 已区分真实启动与注入环境，明确临时副本、两个原生版本、测试专用目标和普通重启清理。已核对 `tests/support/host.rs`、`src/cli/mod.rs`、`src/upgrade/tests.rs`、清单与锁文件。
- **已解决 P1-04**　默认工作区测试跳过被忽略的升级用例。按 M3 §5 和现有 CI，E2–E3 明确 Windows 原生 job 单独执行并核对一项通过，验证旧进程运行中替换、新版重启与清理，另记真机结果。已核对版本来源、回环启动参数与快捷入口顺序。
- **已解决 P1-05**　技能预览可能展示无法保存的草案。D4 和 §4 第 14 行据 `distill_skill.go`、`distill_skill_dryrun_test.go` 与 Rust `render_skill_md` 统一预览和保存校验，复核失败提示、截断、草案来源与零写入断言。
- **已解决 P1-06**　记忆通知混淆保存成功与已有人工确认。D4、E3 据 `internal/memory/hook.go`、`observe.go` 和 Rust `memory_hook/observe.rs` 区分保存、拒绝覆盖、写入失败及静默分支，复核并发确认场景。
- **已解决 P1-07**　启动信任与工具审批边界不清。D8 据 D12、`src/cli/headless.rs` 与 `tests/cli_session_nosave.rs` 保留 TTY 下 `-p` 的分域授权及三类免询问情形。§4 第 16、22 行对照 `commands.go` 区分临时 ID 与已保存会话。
- **未解决 P0/P1**　无。**延后 P2**　无新增。Plan 4 已记录的剪贴板替身偶发超时随 E1 复跑观察。
- **最终开工结论**　具备开工条件。本记录只确认执行计划，实施、CI 和真机验收尚未开始。

## 实施覆盖与验证记录

本轮在 `feat/m3-plan5-tui-integration` 实施，基于 `265ae1fd015bae2a47df01079ee797aeeef3868d`。本地 Seek 锁定为 `cb27b90d2979f5f840526100b28ade586d034df9`，仅作静态核对。正文第 1–175 行的 SHA-256 与冻结记录一致。下表使用 §3 的 A、C、T 路径缩写，上游未注明目录的文件均在 `internal/tui/`。

| 范围 | 本地上游行为锚点 | Rust 实现和验证入口 |
| --- | --- | --- |
| D1 | `commands.go` 注册和分发、`update_menu.go`、`streamend_test.go` | T `commands.rs`、`menu.rs`、`interaction.rs`、`update.rs`。TUI `commands` 对照 29 条规范命令与 5 个别名，`interaction` 验证未知命令、延迟结果失效、面板关闭后才发排队消息 |
| D2 | `approval_test.go`、`update_batch_test.go`、`plan_render_test.go`、`mode_test.go` | T `modal.rs`、`agent_stream.rs` 和 C `tui_host.rs`。TUI `modal` 核对真实 Policy 授权范围、并发批次、选项预览、拒绝与取消。已关闭审批的按键不得授权下一请求。TUI `interaction` 覆盖步骤面板与模式退出 |
| D3 | `commands.go`、`help_test.go`、`guards_test.go` | T `menu.rs`、C `tui_host.rs`。TUI `commands` 核对帮助、键位和选择器，`interaction` 检查密钥遮罩，根 `cli_tui` 检查语言与密钥保存、对话请求和输出不带新密钥 |
| D4 | `distill_test.go`、`distill_skill_dryrun_test.go`、`observe.go`、`internal/memory/hook.go` | T `distill_modal.rs`、`observe.rs`，C `tui_distill.rs`。TUI `distill_modal` 验两种到达顺序、失败隔离、编辑、预览与保存提示。根库 `manual_skill_save_publishes_a_reviewable_draft_with_provenance` 读回草案与 sidecar，Agent `memory_hook` 和根 `cli_skilldistill` 复核观察和自动路径 |
| D5 | `update_agent.go`、`persist_test.go`、`expandfiles_test.go`、`imgpaste_test.go` | A `session.rs`、C `tui_session.rs`、`vision.rs`。根 `tui_session` 验流中改设置、关机持久化、分支身份与授权、取消压缩和无盘恢复。根库 `pasted_image_ranges_preserve_multibyte_text_and_do_not_duplicate_typed_paths` 验中文、空格、重叠区间与取消 |
| D6 | `commands.go` 中评审和检查点、`commands_test.go`、`streamend_test.go` | T `review.rs`、C `tui_review`、`tui_host.rs`。TUI `review` 验参数、提示和 15,000 字节边界。根库 `cli::tui_review::tests` 使用临时 Git 仓库和 Rust 编译的 gh 替身，验证差异截断、分支选择、认证、取消与超时。复用 `cli_checkpoint`、`cli_subcommands_buffered` |
| D7 | `upgradecheck_test.go`、`goal_test.go`、`subagent_wake.go` | T `run.rs`、`interaction.rs` 及 C `tui_host.rs` 复用根包 Upgrader 和已有 M4Slots。根 `cli_upgrade`、`upgrade::tests::tui_receives_only_download_progress_and_owns_the_final_outcome` 核对升级策略与单次终态。M4 功能仍按 §4 降级 |
| D8 | `cmd/seek/main.go`、`cmd/seek/setup_test.go`、`run.go` | C `headless.rs`、`setup.rs`、T `run.rs`。根 `m2_headless`、`cli_tui`、`cli_contract`、`cli_plan_resume`、`cli_json_ndjson` 覆盖真实 builder、脚本终端、回环 ping、继续会话与打印分流。Windows PATH 由既有 `cli_pathprompt` 替身单独验证 |
| E1 | `view_test.go`、`cmd/seek/hooks_trust_test.go`、`docs/guide-windows.md` | TUI `product_overlays_resize_and_restore_the_active_plan_in_both_themes` 在 40、80、120 列和深浅主题切换帮助、审批、问答与提炼。根 `inline_no_save_preserves_all_three_trees_through_attachments_and_switches` 在 DeepSeek 与 OpenCode 各跑空目录和预存目录，比较三棵目录树与旧目录诱饵，检查回环请求与新会话 |
| E2 | §5 原生升级验收 | `src/upgrade/tests/roundtrip.rs` 构建两版独立副本，注入回环源。试运行保留原字节，真实替换期间旧进程仍在处理请求，退出后验证新版本和普通启动。Windows job 显式执行精确用例，零匹配判失败 |

### 本地验证与未验范围

- 本地环境为 macOS arm64，Rust 1.90.0。格式检查、锁定工作区 check、Clippy 拒绝警告、默认及全特性依赖图测试均通过，两组依赖图各 9 项。
- `upgrade::tests::native_release_roundtrip` 单独执行并通过 1 项，版本从 0.1.0 到 1.2.3。仅操作临时目录的副本。Windows 运行中替换及 `.old` 断言待 Windows 原生 runner。
- 终端覆盖使用 TestBackend 和隔离子进程。§5 真机表中的 macOS、Linux、Windows 手测均待验。三平台原生 CI、Linux musl 静态检查及 Windows 专项结果尚未取得。此记录不作 M3 签收或合并结论。
- 工作区全测在允许本机回环和子进程的环境执行。最终 `cargo test --workspace --locked --no-fail-fast -- -q` 退出码 0，零失败，默认忽略 8 项，其中原生升级另行执行通过。首次沙箱内运行遇到回环权限拒绝，未作为产品失败计入。
- 复测中，既有 `arbitrate-tools/tests/bgjob.rs` 的 `foreground_head_tail_preservation_65k_overlap_and_128k_burst` 和 `four_concurrent_process_jobs_have_independent_pipe_eof` 各出现一次子进程退出码 9、输出为空。单测、整组和最终工作区全测均已观察到通过。根因未确认，保留为复测观察项，未修改该模块、放宽断言或跳过用例。
- `git diff --check` 和新增文件空白检查通过。未引入 Go 源码、构建或运行环境，Cargo 清单、锁文件及三份冻结资产无变动。
