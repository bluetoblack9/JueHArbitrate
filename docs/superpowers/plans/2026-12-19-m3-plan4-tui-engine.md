# M3 Plan 4｜Inline TUI 核心引擎、渲染与输入

**交付目标**　在 `arbitrate-tui` 中把 Plan 1 的原型接成可连续对话的库入口。用同一套事件循环、渲染器和输入处理器驱动真实终端及无 TTY 测试。用户可看到历史和实时回复、编辑多行输入、粘贴图片、补全文件、排队或打断请求，退出后保留终端历史和会话统计。

## 0. 基线与执行顺序

- Rust 基线为 `main @ a794b8230d308ab0fc53874f8bd1c369abc4fd61`。前置 Plan 1、2 已合入，Plan 3 已通过 PR #23 合入。核对 [项目约定](../../../AGENTS.md)、[总纲](../../seek-rust-rewrite-plan.md#重写与评审边界)、[迁移表](../../MIGRATION.md#32-m3)、[M3](../../plans/m3-tui.md) §1、§2 M3.3 批 C、§3.3、§4–5、§7、[D03–D05、D08、D10、D18、D21](../../DECISIONS.md) 与 [CLI 契约](../../cli-source-audit.md)。
- 按本机 `UPSTREAM-REFERENCE.local.txt` 优先、[仓库记录](../../../UPSTREAM-REFERENCE.txt) 兜底定位 Seek。仅静态阅读 `cb27b90d2979f5f840526100b28ade586d034df9` 的源码、调用链、同包测试及关联设计。缺本地仓库或锁定提交即停止，请开发者补齐。以下上游文件默认相对 `internal/tui/`。Rust 文件默认相对 [crates/arbitrate-tui](../../../crates/arbitrate-tui/)，模块名对应 `src/`。
- 固定工具链、edition 2024。只用 Rust 测试、合成事件和自有 fixture，禁止引入 Go 源码、程序、工具链、脚本依赖、teatest 或上游运行输出。保持冻结资产原字节，保留 DeepSeek、协议和 `SEEK_*`，品牌、帮助和命令使用 `arbitrate`。沿用 `Paths`、`~/.arbitrate` 和项目 `.arbitrate`，不探测、解析或迁移旧目录或配置。
- 复用 [现有依赖](../../../crates/arbitrate-tui/Cargo.toml) 和 [分层限制](../../../tests/dependency_graph.rs)。不反向依赖根包或 `surfaces`，不把 UI 或 Tokio 下沉到 core/state，不新增网络、系统剪贴板库、C 高亮或构建脚本。Task 2 如需 Unix 终端属性和轮询，在 `Cargo.toml` 的 Unix 依赖上为已锁定的 `rustix 1.1.6` 保留 `process` 并启用 `termios`、`event`。若涉及锁文件，核对最小差异和传递依赖，不能解锁整仓。
- 先做 Task 1，Task 2 → 3 → 4 与 Task 5 → 6、7 可分开推进。Task 8 汇合 4–7，Task 9 依赖 1、2、4，Task 10 接入全部能力，最后做 Task 11。每项先在指定 Rust 测试目标写可复现的失败用例再实现，按 §5 复跑。保留既有 Spike 测试及公开端口可用。执行时另记实际覆盖，复核时不把拟增目标视作已存在。
- Plan 4 不替换裸交互 CLI stub。Plan 5 负责真实 `SessionRuntime` 适配、命令表与 29 个命令、参数选择器、审批与单批问答、Plan 任务清单、帮助和审阅界面、升级探测、信号安装、退出保存与三平台终端手测。这里交付这些入口共用的调度、按键仲裁、显示数据和可驱动的宿主接口。M4 能力仅经已有 `M4Slots` 预留，默认全部 `None`。

## 1. 运行时契约

### Task 1　建立可执行的 Model、消息和效果边界

**文件**　新增 `model.rs`、`msg.rs`、`update.rs`，扩展 `lib.rs`、[elm.rs](../../../crates/arbitrate-tui/src/elm.rs)、[ports.rs](../../../crates/arbitrate-tui/src/ports.rs)、[loop_driver.rs](../../../crates/arbitrate-tui/src/loop_driver.rs) 和 `test_driver.rs`。对照 `model.go:738–879`、`messages.go`、`update.go`。

- [ ] 落地 `Model: AppModel`。按职责保存会话身份及版本、轮次和计时、用量快照、模式、布局、编辑器、临时菜单、当前回复、工具和异步操作身份。`update` 仅同步转换状态并返回有序效果。绘制与高度计算共享纯布局函数。时间、环境、文件系统、Agent、终端、计价快照和子进程均由外层采集或执行。单调时间计算耗时，UTC Unix 秒计算价格，伪时钟可独立推进。
- [ ] 保留 `CoreMsg/CoreEffect` 和 `run_event_loop` 现有调用。将原循环抽成可共用的选择与执行逻辑，生产 `Msg/Effect` 包装核心消息与效果，补齐启动、准备提交、分发、模式同步、清屏、响铃、按键记录、扫描、剪贴板、建议、统计快照与异步失败。现有循环把泛型限制为核心枚举且只接收外部传入的 `ActiveTurn`，必须使生产路径能在同一循环内反复建立、接收、释放新流。完成消息携带具体结果类型和操作身份，不用字符串拼装或解析路径、附件与令牌。
- [ ] 复用 `TuiOptions::new`、`AgentHandle`、`LoopChannels`、`TurnCancelSlot` 和可取消的通道适配器。补充启动快照与可注入服务，输入为会话 ID、历史、模型/effort、模式、CWD、provider、版本、主题、键表及读数。宿主提供附件展开、预测准备、模式变更与撤销预批准、剪贴板、命令意图和模态按键接收接口。Plan 4 提供内存替身与真实终端适配。Plan 5 提供实际宿主，不能要求 `AgentHandle` 持有跨 await 的可变 Agent 借用。
- [ ] 每次提交分配独立编号，包含展开阶段。会话切换、新提交、取消及退出使不再适用的回包失效。排队输入只保存待派发数据。旧流仍须排空并完成清理。区分提交编号、编辑版本和真实会话轮次，避免仅用历史长度判断。启动快照区分恢复标志、消息历史和已提交计数。按 [M2 Schema §2](../../m2-state-schema.md) 的 Rust 会话头 `turns/tool_calls` 初始化，含显式的零。仅无会话头的内存历史按 assistant 数量与其工具调用重建。分支复制和摘要预填的历史可回放，子会话计数仍从零开始。恢复已有对话才置 resumed，新建或刚切入的子会话不因继承历史而标成恢复。不从当前运行的 Ledger 增量反推历史。

**验收 R1**　扩展 `tests/contracts.rs` 和新增 `tests/runtime.rs`。本步用注入的模拟效果完成消息检验协议，Task 10 再验证真实派发。用 `TestHarness` 对同一事件序列断言相同状态、效果顺序与单元格。覆盖空启动、混合角色恢复、父历史非空但子计数为零及新增一轮后的恢复、零可选端口、无 I/O 的 update、两次提交及过期回包。保留已有最小模型、通道和 M4 空槽用例。

## 2. C1 内容渲染与流式提交

### Task 2　双主题、探测与欢迎横幅

**文件**　新增 `styles.rs`、`banner.rs`，在 `run.rs` 准备启动数据。复用 `markdown::ThemeKind` 与 `MarkdownPalette`。对照 `styles.go`、`banner.go`、`view.go:54` 和 `cmd/seek/main.go` 的主题选择。

- [ ] 会话只解析一次主题。显式 `--theme=dark|light` 优先，其余按 auto，接受有效 `SEEK_STYLE=dark|light`。未设置覆盖且 stdin/stdout 同为 TTY 才允许探测。非空但无效的 `SEEK_STYLE` 安全回退 dark，不能触发查询。非 TTY、管道和 Windows `CONIN$` 零查询，无法安全探测回退 dark。探测在回放、常驻 raw mode 与常规输入事件读取前完成。Unix 短时保存终端属性、关闭回显与规范行缓冲，有限时地发送并读取 OSC 11，解析 `rgb:R/G/B` 的各通道及 BEL 或 ST 结束符，按通道位数归一到 [0,1]，用 sRGB 相对亮度比较黑白前景对比度，黑色前景对比度更高时选择 light。所有退出路径恢复属性，超时、畸形、无能力均回退 dark。
- [ ] 在 `loop_driver.rs` 的唯一终端读线程上增加启动阶段，按字节处理探测，禁止把 OSC 半包交给已解码的 `KeyEvent`。有待处理输入时跳过查询。以单调时钟限制查询与收尾共 150 ms，最多解析 256 字节响应。前 120 ms 等待完整回复，超时后不再改变主题，剩余预算仅用于识别并丢弃本次迟到或分段回包，绝不清空输入队列。保留相邻的普通输入，在读源内将暂存的完整按键转换为 `TerminalInput`，按原顺序先行投递。恢复临时属性并向启动方交付主题后暂停读取，等启动方完成回放和 Inline 初始化才切换到 `CrosstermInputSource`。启动失败或取消也必须唤醒并回收该线程。
- [ ] 消息、菜单、状态栏和 Markdown 共享结果。按上游语义色表覆盖正文、弱提示、思考、工具、成功、错误与强调。暗色正文/弱提示/思考用 xterm 250/241/242，浅色 235/245/243。按 `styles_test.go` 使用的背景和相对亮度复算对比度，正文至少为弱提示的 3 倍，思考比弱提示更显眼，两主题弱提示对比度之比不超过 1.5。
- [ ] 欢迎区域仅在新会话无回放对话、`turns == 0` 且提交历史为空时随实时帧显示，首次有效提交后消失。九字母 `ARBITRATE` 采用 5×7 字模、间隔 1、左缩进 2，共 55 列。按上三行/中一行/下三行的 117/80/38 渐变显示。保留五帧，按 0、2、4、6、9 个字母分组，首个 tick 立即，后续每 150 ms，最终帧或隐藏后停表。空间不足用单行品牌与元信息，长 CWD 按显示宽度截短。版本、作者取项目元数据，已有构建信息可显示七位短提交及脏标记 `+`，缺失时只显示版本或 dev，不启动 Git。沿用 `core::i18n` 的 `view.starting`、`view.provider_banner`、`view.thinking*`、`view.queue.*`，有 provider 名时独立显示提示。

**验收 V1**　`tests/render.rs` 用探测替身计数，测覆盖优先级、双端门控、分段返回、回复跨过 120 ms 截止点、前后相邻中英文按键顺序、150 ms 无响应退出、错误恢复及中英文提示。用虚拟 tick 验证五帧、54/55 列、短窗口、首提交与恢复。断言实际颜色与对比度，不以快照替代数值。

### Task 3　消息块、工具、思考与回放

**文件**　新增 `render.rs`、`replay.rs`，复用 [markdown.rs](../../../crates/arbitrate-tui/src/markdown.rs)。对照 `view.go:1247` 起、`replay.go`、`run.go` 和 `docs/pitfalls.md`。

- [ ] `render_user_block`、`render_assistant_block`、`render_tool_result_line` 返回有样式的行，实时提交与回放共用。用户显示 `▌ you`、高亮 `@` 引用，行首 `[image: `、`[file: ` 附件标记淡显。助手显示 `▸ arbitrate`，正文走 D21 的 `render_markdown`。纯工具调用无空助手块。消息、工具结果、路径及外部提示中的终端控制串不得直接写入终端。零宽返回空，正宽在扣除缩进后按字素簇折行，单簇超宽降级为 `?`，保留原文供 resize。窄表按表头与值展开。
- [ ] 默认隐藏思考，流中显示 spinner、耗时与切换提示。切换 `ToggleReasoning` 后显示弱色斜体、标题和 `│ ` 左栏。按 `width - 2` 饱和折行，尾部上限 `max(chunkThreshold - 4, 3)`，超限首行提示更早内容折叠，余行显示最新内容，再受整帧上限约束。开关不重绘已提交历史。
- [ ] 工具成功行包含名称、参数摘要、结果 UTF-8 字节数、可用耗时与 completion token。参数换行转空格，截前 80 个 Unicode 标量再加省略号。`Skill` 单独解析 `name`，失败用 `?`，活动和结果均显示粗体 `✦ skill:`。成功附首个 diff 围栏的正文，普通成功不展开结果。错误头与原因红色，保留多段 diff。新增绿、删除红、文件头及 hunk 和上下文弱色。审批 diff 24 行滚动归 Plan 5。
- [ ] 回放只读 Rust 消息，取实测 stdout 宽度，未知、零或非 TTY 回退 80。跳过 system，user 清空工具索引，每条 assistant 重建本轮 call ID 到名称和参数的映射，忽略孤立结果，缺少时长与 token 时省略。默认隐藏思考。非空历史批量写 stdout 一次并刷新，空历史不写。回放不改 Tracker、会话或草案。

**验收 V2**　`tests/render.rs`、`tests/replay.rs`。对相同宽度、主题、内容和元数据比较实时与回放的行和样式。分块可有续标，完整回复回放一块，按内容顺序核验无重漏。覆盖跨轮同 ID、纯工具轮、孤立结果、空历史、Skill 错误、多段 diff、超长思考和控制符。保留 `tests/markdown_spike.rs` 的全部语言、未知语言、引用、列表、表格、URL、中文和 emoji 规格。

### Task 4　流事件、工具与安全分块

**文件**　新增 `agent_stream.rs`，接入 `update.rs`、`render.rs`、[terminal.rs](../../../crates/arbitrate-tui/src/terminal.rs)。以 [Rust Event](../../../crates/arbitrate-agent/src/events.rs) 和 `update_agent.go:254–701,820`、`view.go:329–358,1357–1396` 为准。

- [ ] 提交前保存用户输入，按图片再文档顺序异步展开，准备期间允许取消。创建本轮子信号并更新 `TurnCancelSlot`，无附件走 `prompt`，有图片或文件走 `prompt_files`。接收器建立成功后先提交展开后的用户块，再消费事件。准备失败或拒绝启动显示诊断并恢复可编辑输入，不伪造活动流。每次新请求清空旧工具、分块、取消标记、建议和估算字节。一次请求可以经历多个 Turn。
- [ ] `AgentStart` 不重置累计值。`TurnStart` 开始计时，`MessageStart` 清空本消息段。`MessageDelta` 区分正文与思考，均计入首 token 和实时字节。预览按显示宽度折行，提交时走 Task 3。`MessageEnd` 仅 assistant 关闭 LLM 计时，保留完整消息供后续读取，已提交部分永不重发。无 delta 时可从最终消息补全缺失的正文。隐藏思考不提交思考原文，开启时仅在最终有正文的助手块附完整思考一次。若正文已全部分块且最终无正文尾段，开启思考时只追加一次仍未显示的完整思考块，使用思考标题与左栏，不补空助手标签。纯工具调用无独立思考块。
- [ ] 布局有效时软阈值 `T = max(height.saturating_sub(10), 4)`，估算按标签一行、可见思考占用及宽度扣 2 的正文折行数，保留末尾换行产生的行。仅正文 delta 触发检查，隐藏思考只占提示行，已显示思考按折叠后高度计。复用 `LiveStreamChunker` 的原文、未提交尾段、`push_delta`、`finish` 与 `active_open_fence`。将触发估算与提交渲染分开，避免用 Markdown 丢弃的尾换行或隐藏的思考全文计算阈值。低于 T 不提交，达到 T 优先在完整行且围栏闭合处刷出。未闭合先延迟，达到 2T 复用现有强制续接，优先完整源行，必要时仅在渲染副本闭合并在下段补开同类、长度和信息串的围栏。遵守 D21 与 Spike 的反引号、波浪号规则，不能清掉未消费的尾段、篡改助手原文或把合成围栏写回历史。续块标 `▸ arbitrate (续)`，中间块不附思考。
- [ ] `ToolExecStart` 按 call ID 记录名称、参数和开始时刻，`ToolDelta` 独立预览、同规则分块，不计入助手字节。`ToolExecEnd` 只清理该调用的临时预览，按 ID 完成计时，提取结果中 `completion ` 后的正整数，提交一次结果。活动区显示运行标签及满 1 秒后的耗时；完成/失败折为同一行计数，保留到流结束，不能因空档闪回等待动画。完成耗时低于 100 ms 省略，未满 1 秒一位小数，其后为整秒或分秒。工具角色 `MessageEnd` 不再重复提交。
- [ ] 处理所有 Plan 事件，批准进入 execute、调整回 analyze 并显示最多 60 字符反馈、取消退出并清状态，步骤更新缓存步骤和索引，供 Task 9 与 Plan 5 使用。复用 `PlanBridge` 已做的策略转换，不能因重放事件再次授权。`TurnEnd` 只累加本轮计数与读取已提交的用量。`AgentEnd` 输出一次轮次页脚，含累计轮/工具数、最近轮 prompt、非零缓存命中百分比、completion、锁定轮费用和可用时长。`ErrorEvent` 关闭计时并输出错误，仍接收后续事件，截断告警之后可有 `TurnEnd`。以接收器关闭并 `wait_idle` 完成为真正流尾，后续派发见 Task 5。

**验收 V3**　新增 `tests/stream.rs`。分别验证 T 前一行、等于 T、围栏延迟、2T、跨 delta 开闭、长单行、最后一个 delta 恰好触发且开启/关闭思考、长思考先到、工具流、并发工具乱序完成、resize 和末段。给已知编号的段落断言每段只提交一次。覆盖无正文、非流式整条、带工具多轮、失败收尾、工具消息不抢计时、Plan 全事件以及批量预批准撤销。保留 `tests/inline_loop.rs` 的真实分块器断言。

## 3. C3 输入与交互

### Task 5　编辑、键位、模式和请求调度

**文件**　新增 `input.rs`、`key_handler.rs`、`keynorm.rs`、`keylog.rs`，接入 `model.rs`、`update.rs`。核对 `model.go:738`、`update_key.go`、`keynorm.go`、`keylog.go`、`update_agent.go:84–208` 和 [core 键表](../../../crates/arbitrate-core/src/keymap.rs)。

- [ ] 初始三行、提示符 `▌ `、无行号和字符数上限。用字素边界保存编辑位置，按显示单元计算折行、光标与可见窗口。支持插入、左右、退格、Delete、上下跨行、常用行首尾与删除编辑操作，resize 保留文本和光标。`Ctrl+J` 和可区分的 `Shift+Enter` 插入 LF。普通 PgUp/PgDn/Home/End 不劫持原生历史滚动。历史上翻只在 trim 后为空或已在浏览时接管，保存草稿；下翻越过末项恢复。历史只收本次真正派发的提示，存展开粘贴后、附件转换前的请求。
- [ ] 在按键规范化前读取原始事件，处理 Press/Repeat，Release 不触发动作。单字符 CR/LF/BS 转 Enter/Enter/Backspace，保留可区分的组合键，BackTab 与 Shift+Tab 同义。通过 `Paths::user_keybindings()`、`keymap::load(path, warn)` 和 `KeyMap::resolve` 加载及替换键表，默认键、来源、冲突与保留键回退沿用 core。告警经缓冲通道交给 UI。Plan 5 在启动与相应重载点注入，禁止在每次绘制读盘。
- [ ] 可选 `SEEK_KEYLOG` 仅在显式非空路径启用，按 `keylog.go` 追加启动时间、毫秒时间、键码、转义文本、规范化前的键串及修饰键。使用独立有序写入器，未设不打开文件、不启动线程，失败不终止对话。不得记录整段粘贴、剪贴板内容和 setup 密钥输入。无盘时保证三个受保护目录零写入，无法排除路径别名时关闭该次日志。
- [ ] 每个按键只由一个消费者完成。依 M3.3 顺序为帮助 → 审批 → 批问 → 单问 → 记忆审阅含编辑 → 技能审阅 → setup 密钥录入 → 通用 picker → `@` → `/` → 普通输入。帮助任意键关闭，重绑后的 Interrupt 同时退出。批问优先于残留单问。模态或专用录入不泄漏到聊天，分支名输入的提交和取消交回专用处理器。菜单未消费的普通编辑键才向下传。Plan 5 的处理器用注入替身验证抢占顺序和原按键仅交付一次。
- [ ] 普通输入先用实际绑定解析。Interrupt 进入退出流程；ClearScreen 清可见区域并重绘，保留 scrollback；ToggleReasoning 切换思考；空输入 ToggleHelp 发帮助意图，非空的 `?` 可键入。CycleMode 默认 Shift+Tab，Ask → Plan/Analyze → Yolo → Ask，互斥并清退出状态，同步宿主策略、提示与 `mode: …`。确保显示与真实权限一致，模式更新失败不展示成功。菜单和建议先于普通 Tab。
- [ ] Submit/Steer 先按 Task 6 处理粘贴和专用录入。展开并 trim 后，已识别命令优先交命令端，即使流中也不排成聊天。空闲空值忽略，非空开始一轮。流中 Enter 仅保留最新队列项，Alt+Enter 设置 steer 并取消当前轮。底部显示优先项的单行 60 字预览。空提交撤回待发并提示。Esc 取消时撤销 Plan 预批准，恢复队列草稿、清 steer，流尾显示 `↰ interrupted`，仅输入仍空且非密钥或分支录入时恢复上一条提示。清理工具与残留预览、恢复焦点后最多派发一项，steer 优先且清队列，其次为未被取消的排队项。无后续请求才进入 Task 8。外部退出不派发。

**验收 I1**　`tests/input.rs` 和 `tests/runtime.rs` 以真实临时键表、合成时间与替身接收器覆盖重绑、冲突、保留键、释放、IME、中文及组合 emoji、跨行编辑、历史与草稿、抢占冲突、日志开关、三态循环、两次排队替换、steer 与 Esc 交错、撤回、专用录入不回填、旧轮未结束不能再 prompt。

### Task 6　多行与图片粘贴

**文件**　新增 `paste.rs`，调用 [clipimage.rs](../../../crates/arbitrate-tui/src/clipimage.rs) 与 Task 1 服务。对照 `paste.go`、`update.go`、`update_key.go`。

- [ ] 先按 Task 5 的活跃接收方分派 `Paste` 与抓图动作。不可编辑的模态不修改聊天草稿，专用录入只向自己的编辑区投递允许的内容，密钥录入不抓图。每个请求绑定接收方、激活代次和插入位置，切换或关闭时取消；迟到回包在插入前重新核验，不能交给后来打开的同类编辑区。非空 bracketed paste 把 CRLF 和单 CR 转 LF，按光标插入。以整个编辑区去掉尾部 LF 后计算行数，最少 1，保留原始尾 LF 到提交前。仅粘贴和 legacy 粘贴换行可触发整段折叠，严格超过三行时显示 `📋 pasted N lines — press Enter to send`，手动换行不折叠。
- [ ] 自动守卫仅 Windows 且 `WT_SESSION`、`TERM_PROGRAM`、`ConEmuPID` 均为空。`SEEK_LEGACY_CONHOST_INPUT` 按大小写无关的 `1/true/on` 或 `0/false/off` 覆盖，其他值回到自动。仅在 Submit/Steer 分支收到实际 Enter 且距最近文本键严格小于 50 ms 时当换行，不能把重绑到其他按键的提交转成换行。WT 的 IME 回车正常提交。
- [ ] `Ctrl+V`、`Ctrl+Shift+V` 与空 Paste 触发异步抓图。复用 `GrabOptions::for_host`、`grab` 和 `read_clipboard_text` 各自 3 秒预算。缺图、命令缺失或抓图超时回退文本，宿主取消不重试。成功插入 `📋 image — press Enter to send`，图片标记在末行末尾且光标在末端时 Backspace 整体删除，行中编辑照常。失败或空文本保持原输入。按发起顺序处理多次粘贴，避免迟到结果覆盖新草稿或跨会话插入。
- [ ] 用编辑区内的有效标记范围关联正文和 `PathBuf`，替换、删除或重复折叠时同步更新。用户手打同名文本不触发附件。提交、队列、steer 及专用录入前只展开仍有效的标记一次，文字还原，图片展开为 `@<path>`。给附件展开端口一并传结构化路径和对应文本范围，带空格的路径不能靠再次空白分词推断。无盘时只用受保护目录外的专用临时目录，延续 Plan 2 截图所有权和清理规则，禁止清理其他文件。

**验收 I2**　`tests/paste.rs` 覆盖 3/4 行、尾 LF、行中插入、重复标记、手动换行、空粘贴、两种快捷键、超时回退与取消、含空格路径、图片和文字混排、退格、流中展开、跨模态迟到结果、专用录入隔离、49/50 ms、WT 与显式覆盖。复跑 `tests/clipimage.rs`，仅用临时目录、替身命令与合成图像。

### Task 7　路径补全与命令菜单边界

**文件**　新增 `filepicker.rs`，在 `key_handler.rs`、`render.rs` 定义菜单选择和补全逻辑。对照 `filepicker.go`、`update_menu.go`、`update_key.go`、`view.go:549–672`。

- [ ] 非空 CWD 启动一次后台扫描，按目录项名字排序后递归，至多收集 5,000 个相对路径再排序。跳过点开头的文件和目录以及 `node_modules/vendor/dist/build/target/__pycache__` 各独立名称，读取失败跳过，不沿目录链接递归。使用协作取消，在逐项读取、排序前后与进入子目录前检查信号，含全忽略目录。不能只丢弃 `spawn_blocking` 句柄。取消或换工作区不安装旧列表，扫描完成按当前输入重新过滤。只读取名字，不读取候选文件内容。
- [ ] 最后一个 `@` 至输入末尾不含空格、Tab 或 LF 即打开。空查询取前 20，忽略大小写，basename 前缀优先于全路径子串，组内稳定，最多 20。高亮实际匹配段，避免小写转换后的偏移切坏 Unicode。上下钳制，8 行窗口及底部提示受高度预算限制。Tab 或有结果的 Enter 替换为 `@<path> `，只补全不提交。无结果 Tab 不改输入，Enter 下传。Esc 只关路径菜单。
- [ ] 注入小型命令表验证顶层 `/` 菜单。每次编辑或粘贴后去掉末尾 LF 再判断，只有以 `/` 开头且不含空格时打开，移除斜杠或进入参数区时关闭并清选择。退格离开参数区时清除自动打开的 picker 并重新过滤。标准名或别名区分大小写做前缀匹配，保持注册顺序。Tab 精确匹配的标准名或别名优先于高亮项并补成标准名加空格；零项 BEL，唯一项直接补，多项先延长标准名最长公共前缀，无增益则补高亮项。Enter 立即派发选中项并清输入，零结果下传。Esc 关菜单并清输入。支持二级 picker 的交接意图，实际清单、参数补全、命令守卫和执行归 Plan 5。

**验收 I3**　`tests/input.rs` 用小型临时树与合成大目录遍历器覆盖隐藏与忽略项、上限、排序、扫描晚到、中文路径、零结果与滚动，验证接受后再次 Enter 才提交。用 `/skill` 与 `/skills` 的精确短名优先、输入空格及退格重开、碰撞别名、部分公共前缀、无增益、流中 Enter 和两个不同 Esc 行为检验菜单边界。

### Task 8　情境提示与建议回复

**文件**　新增 `placeholder.rs`，接入 `ports.rs`、`update.rs`、`render.rs`、`key_handler.rs`、`agent_stream.rs`。对照 `placeholder.go`、`update_agent.go:209–252`、`update.go`、`view.go:306,1277` 和 `docs/prd/archive/feature-suggested-reply.md` §3、§4.4。

- [ ] 输入框提示按 YOLO 警告 → 谷时提示 → 首轮欢迎 → 缓存健康 → 轮播依次选择。至少三轮且累计命中率 ≥80% 且命中数为正才提示热缓存；低于 30% 且累计 prompt token >1,000 时提示低命中。其余按 `(turns - 1) % 7` 轮播引用文件、命令、深度思考、取消、历史、思考折叠、模式切换。初始化、轮次结算、流结束、模式改变与分钟 tick 均刷新。
- [ ] 仅自然完成、无待发请求、编辑区空、无专用录入且允许建议时发起。为 `ports.rs` 增加可替换的预测准备入口，对接 [SessionRuntime::history_snapshot](../../../crates/arbitrate-agent/src/session.rs) 的独立快照语义。复用 `Agent::prepare_prediction` 对开关、活动态、车道、最后一条非工具助手输出及 `should_predict` 的判定。网络调用在锁外，沿用 [Predictor::suggest](../../../crates/arbitrate-agent/src/suggester.rs) 的后缀选择、超时、token 预算、禁思考与清洗，失败或空结果不显示。不可在模型线程上等待网络或借用可变 Agent。
- [ ] 完成时核对会话 ID、真实 turn_version、编辑版本、空闲、输入和菜单状态。映射 `ports::PredictionToken` 与 session 层同名令牌的两个字段，不能强转或只比较消息条数。通过现有 `AgentHandle::record_prediction` 单次提交，由宿主再校验并完成助手元数据附加和必要的串行持久化，不再单独 `attach_predicted_next`，不新增聊天消息。取消、提交、切会话和退出使旧预测失效，按 [session.rs:697–743](../../../crates/arbitrate-agent/src/session.rs) 将回写、下一次 prompt、会话切换和退出串行化。回写已进入磁盘阶段时暂存后续意图，允许重绘和取消。等待回写结束并完成内存附加后再执行后续意图，禁止直接丢弃写 future。回写完成后再次核验身份、编辑版本与待提交状态才展示。无盘仅内存。回写拒绝或失败不显示过期结果。
- [ ] 在分隔线下、输入区上方显示弱色单行 `↳ tab: …`，压缩换行并按剩余列截短，完整建议另存。普通空输入 Tab 填入并隐藏，不直接发送。Esc、输入编辑与提交取消可见性，保留已写入的校准元数据。专用录入不显示，不把提示当成草稿。

**验收 I4**　新增 `tests/suggestions.rs`。伪时钟与可暂停预测替身验证提示优先级和阈值两侧，禁用、取消、失败、工具派发及队列路径零调用，输入后清空、同 ID 新轮次、不同 ID 同轮次、重复完成、取消后迟到均不误写。验证 Tab 仅填入、菜单抢占、后续编辑再发送、无盘零文件、以屏障延迟回写时分别 Enter、切会话和退出。断言仍会重绘，新请求只能在旧助手回写完成后启动，旧建议不在新轮显示。

## 4. C4 状态与 C2 运行时集成

### Task 9　状态栏、时钟与退出统计

**文件**　新增 `statusbar.rs`、`summary.rs`，接入 `model.rs`、`agent_stream.rs` 和 `render.rs`。对照 `statusbar.go`、`view.go:360–413`、`summary.go`、`update_agent.go`。使用 [Tracker](../../../crates/arbitrate-core/src/cache.rs)、[budget](../../../crates/arbitrate-core/src/budget.rs) 与 [pricing](../../../crates/arbitrate-core/src/pricing.rs)。

- [ ] 状态栏是最后一行。左侧依次为品牌、模型、模式、goal、effort、实时流、新版本；右侧为累计缓存、累计费用、上下文预算、时段、agents、bg done、cron。普通模式无徽章，YOLO 优先于 PLAN。支持 `PLAN:ANALYZE`、`PLAN:EXEC N/M`，完成和跳过均计入已完成。high 弱色、max 强调。仅展示注入的升级标签和可用徽章。M4 计数通过快照替身测试，实际槽位为空时隐藏，不能虚构真实数据。
- [ ] 开流第一秒显示 `● streaming`，随后为秒或分秒，字节数非零时加 `↓~Xtok`。估算按本次提交以来助手正文与思考 UTF-8 字节总数整除 4，跨分块和 Turn 保留；千以上用一位小数加 k。等待首段有 spinner 和耗时，隐藏思考及活动工具也随短 tick 更新。
- [ ] [Ledger::commit](../../../crates/arbitrate-agent/src/session.rs) 在 `TurnEnd` 前已记录用量且保存元数据。UI 只读取快照，不能再次 `record` 或在流尾自行保存会话。缓存命中率 ≥80% 用成功色，成本读 `cumulative_cost()`，轮次页脚读 `last_cost()`。切换模型或峰谷不重算历史。按 M3 §1 使用 `last().prompt_tokens` 计算 ctx 与裁剪优先级。60% 起显示警告，75% 起临界加 `/compact soon`，不封顶。时段每分钟读 `current_tier/next_transition`，谷时仅显示时段，峰时只对未来转换显示倒计时，不足一分钟显示 `<1m`。
- [ ] 预留两列安全余量，左右常规间隔至少两列。按低→中→高删除，同级先右后左、从末尾开始。低为品牌、effort、时段、升级、普通 ctx、cron；中为缓存、费用、agents、bg done；高为 goal 和警告 ctx。固定模型、模式、实时流和临界 ctx，极窄时仍按显示单元安全裁剪。零宽不绘制，不因图标、CJK 或长模型标识折出额外一行。
- [ ] `TurnStart` 开启 LLM 与整轮计时，首个助手推理或正文 delta 只采样一次，assistant `MessageEnd` 封闭 LLM 时段，tool 消息不封闭。`TurnEnd` 关闭整轮，错误、AgentEnd、取消后流关闭兜底，均不重复累加。并发工具时长按调用求和。轮数、工具数和本次 completion 只随 `TurnEnd` 累加。恢复按 Task 1 继承该会话已提交的轮次、调用数及 Tracker 基数，本次计时清零，提供新会话重置入口。
- [ ] 正常退出先恢复终端，再向 stderr 输出可恢复会话的 `session: <id>  (arbitrate --resume <id>)` 与统计。无盘不提示恢复。首行 `· ` 起，依次为累计 turns、tools、prompt 与缓存率、completion、total、费用和可选 `resumed`。第二行仅列可用的本次 llm、tools、平均首 token 秒数（一位小数）及整数 tok/s（本次 completion 除以 LLM 秒数）。无计时省略第二行，零轮且无首 token 样本省略统计。

**验收 S1**　新增 `tests/status.rs`。宽度 0、1、12、40、80、120、宽屏及逐列收窄测试验证文本、样式、裁剪顺序和每行宽度。覆盖 59/60 秒、阈值上下、跨时段、模型切换、不重复记账、`seal()` 后 ctx 归零保留累计、工具耗时剔除、错误和取消、恢复即退出、带父历史的分支从零计数、空会话与无盘 stderr。以 2 秒 LLM、8 秒工具、100 completion 验证 50 tok/s。

### Task 10　接通 Inline 主循环与终端恢复

**文件**　在 `lib.rs` 导出 `run`，接通 `run.rs`、`loop_driver.rs`、`terminal.rs`、`test_driver.rs` 及以上模块。对照 `run.go`、`model.go:828`、`update.go`、`view.go:54–328`。

- [ ] 提供异步库入口 `run`，接收 Task 1 启动数据、端口和通道，返回可传播的运行结果。提取泛型 Backend、读源、stdout/stderr writer 与时钟可替换的内层入口。先启动 Task 2 的读源准备阶段，完成主题交接并暂停读源，取得尺寸并回放，再用 `InlineTerminal::enter_stdout` 进入 raw mode、启用 bracketed paste 并安装恢复保护。通知同一线程恢复普通事件读取，首次按实测尺寸布局。启动握手独立于有界输入队列，禁止等待 UI 尚未开始消费的按键。无 alt-screen、鼠标捕获或偷读 stdin 的并行任务。
- [ ] 同一 `tokio::select!` 驱动有界终端输入、活动流、可选审批/问答/通知、后台完成、外部取消、分钟状态、有限横幅和短动画 tick。关闭的可选通道移出选择，真实输入 EOF 或读错可退出，测试未注入读端不等于 EOF。后台扫描、磁盘日志和阻塞适配用可停止的专用线程或 `spawn_blocking`，异步剪贴板与预测由可追踪任务执行。不得让生产者在满队列上阻止退出。渲染错误也必须走统一收尾。
- [ ] 自上而下排列欢迎区、provider 提示、未来 Plan 面板插槽、等待或工具行、正文和思考尾部，底区为队列提示、活动菜单或模态插槽、分隔线、可选建议、输入和状态栏。以真实布局高度申请 Inline，不填尾部空白行。先留输入光标、状态和必要交互空间，再收缩顶部与预览。仅一行时优先可编辑光标。零尺寸暂停绘制，恢复后重排。resize 只更新未提交内容，不重复提交历史。
- [ ] 通过 `InlineTerminal` 的 `insert_before` 有序提交。现有 `commit_scrollback` 在零尺寸时直接返回成功，不能用它确认写入。保留兼容入口，抽取返回已写行数或需暂缓状态的提交方法。排队保存可重排的内容和必要样式，方法内以实际尺寸确认可写，遇列宽改变先重排尚未写出的部分。仅在后端确认后移除对应段。零尺寸时暂存未写的内容，恢复后按新宽度写一次。超长提交按后端可表示的高度分批，防止 `u16` 行数截断。提交后即使终端缩短仍可重绘。正常退出时不能在零尺寸下无限等待 resize。
- [ ] 退出先拒绝新工作，通知本轮及后台任务取消，关闭输入接收端并 join 读线程，释放审批、问答通道及未决回复，排空事件并 `wait_idle`。回收已启动的工作，尤其不得丢弃已开始的写入。任何正常、外部取消、启动失败、绘制或提交失败都要恢复光标、粘贴与 raw 状态，保留首个错误。复用 `RestoreCoordinator` 与 panic hook。二次强退前显式恢复，信号源和最终 `SessionRuntime::shutdown` 由 Plan 5 安装与调用。

**验收 R2**　`tests/runtime.rs` 用相同生产循环、内存 Agent、可控读线程与 `TestBackend` 贯穿欢迎、输入、两轮响应、工具、队列、取消、恢复回放和退出。用屏障保持扫描或预测未完成，验证 current_thread 仍处理输入和重绘。覆盖输入背压、关闭通道无忙轮询、首帧/中途绘制失败、忽略项遍历中取消并回收、退出时未决回调、预检后写入前归零又恢复且内容恰好提交一次、超长历史、缩放无残留。记录 writer 与终端操作顺序，验证按字节探测完成后无竞争读、回放或初始化失败能回收暂停线程、stdout 回放先于常驻 raw、恢复先于 stderr、无额外输出。复跑 `tests/inline_loop.rs` 中的 panic 与二次信号替身。

## 5. 验收与追溯

### Task 11　执行测试、核对边界并交付

- [ ] 针对每组先按规格写断言，再做 `TestBackend` 单元格和 `insta` 快照。双主题各覆盖 40/80/120 列的欢迎、消息与工具、思考、菜单、输入和状态栏组合，补测 0/1/12 列及高度 0/1、缩放和宽字符。检查非默认色、样式、光标坐标、实际显示宽度、滚动区和尾部残影。人工逐行检查新快照，不批量接受，不把当前实现打印结果当成规格。
- [ ] 仅在实施时执行下列命令。测试进程不改全局环境或真实剪贴板、PATH 和用户文件。三目录禁写验收对 `SEEK_HOME`、`SEEK_SESSIONS_DIR` 和项目 `.arbitrate` 分别做缺失、已有两种快照，启用无盘并触发粘贴、按键日志、预测与退出。放置旧目录诱饵验证无读取和改写。Plan 5 扩展为真实宿主与所有命令的联合验收。

```sh
cargo test --locked -p arbitrate-tui --test contracts --test inline_loop --test runtime -- -q
cargo test --locked -p arbitrate-tui --test markdown_spike --test render --test replay --test stream -- -q
cargo test --locked -p arbitrate-tui --test input --test paste --test clipimage --test suggestions --test status -- -q
cargo test --locked -p arbitrate-agent --test session_runtime -- -q
cargo test --locked -p arbitrate --test m2_headless -- -q
cargo test --workspace --locked --test dependency_graph -- -q
cargo test --workspace --all-features --locked --test dependency_graph -- -q
cargo fmt --check --all
cargo check --workspace --locked
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

- [ ] 按 [代码评审](../../workflows/code-review.md) 记录实际平台、测试数量、忽略原因、人工快照结论和实现指纹。按 [CI](../../../.github/workflows/ci.yml) 核实实现 SHA 的 Linux、macOS、Windows 原生结果，包含 Windows 构建、Linux 依赖审计、musl 静态链接、版本、升级试运行和 Inline Spike 冒烟。合并前在同一 PR 归档、更新迁移表并补记 Plan 3 已签收（PR #23，`a794b82`）。若调整跨层接口，同一 PR 同步 M3 §3.3。M3 总签收与真实终端手测留 Plan 5。

### 本地 Seek 行为覆盖表

下列为计划映射。实施时在评审记录后追加实际 Rust 测试名、平台和结果。上游用例仅用于核对场景。

| 上游源码、设计或同包测试 | 本阶段任务与 Rust 验收 |
| --- | --- |
| `model.go`、`messages.go`、`guards_test.go` 的 `TestNew_TurnCount*`、`run.go` | Task 1、10 · R1/R2 初始化、恢复和事件源生命周期。Rust 有会话头时按 M3 §3.3 和 M2 Schema §2.2 保留子会话独立计数 |
| `styles_test.go` 的 `TestPalettes_*`、`banner_test.go` 的 `TestBannerWithLettersRevealed_*`、`TestFormatVersion_*`、`cmd/seek/main_test.go` 的 `TestDetectGlamourStyle_*` | Task 2、10 · V1/R2 探测交接、色彩、动画。按 `View` 与 `TestView_WelcomeBanner*` 在实时区呈现，品牌变长后调整字模与阈值 |
| `view_test.go` 的 `TestRenderAssistantBlock_*`、`TestRenderToolResultLine_*`、`TestColorizeDiffBlocks_*`、`view_marker_test.go`、`replay_test.go` 的 `TestRenderReplayHistory_*` | Task 3 · V2 共享块、标记、工具、历史。按 D21 使用实际宽度，零宽用户回放不交给终端自行折行 |
| `chunk_test.go` 的 `TestChunkCommit_*`、`TestStreamDeltaBytes_CountsReasoning`、`stream_test.go`、`view_test.go` 的 `TestView_ShownReasoningFoldsToTail`、`TestView_ToolSlotPersistsUntilStreamEnd` | Task 4、10 · V3/R2。以 Plan 1 的分块器续接硬上限处的围栏，源文本不变 |
| `update_test.go` 的 Plan、ShiftTab、队列和菜单系列，`keynorm_test.go`、`streamend_test.go`、`help_test.go`、`update_batch_test.go` | Task 4、5、7 · V3/I1/I3。上游部分菜单分支先于通用 picker，碰撞时遵守 M3.3 明定的抢占顺序。模态内部动作和 Plan 清单归 Plan 5 |
| `paste_test.go`、`imgpaste_test.go`、`update_test.go` 的 `TestPasteFolding_*`、`TestUpdate_EmptyPasteGrabsImage`、`TestBackspace_DeletesImageMarkerAtomically`、`TestEnterSubmitsOutsideLegacyConhost` | Task 5、6 · I1/I2 录入隔离、折叠、抓图回退、Windows 输入与 D10 无盘 |
| `filepicker_test.go` 的 `TestFilterPaths_*`、`update_menu.go`、`TestHandleKey_CommandMenuOpen_TabAliasAcceptsCanonical`、`TestHandleKey_CommandMenuOpen_TabAtLcpAcceptsHighlighted` | Task 7 · I3 路径优先级、别名与无增益补全，实际命令入口归 Plan 5 |
| `placeholder_test.go`、`docs/prd/archive/feature-suggested-reply.md`、`internal/suggester/suggester_test.go` | Task 8 · I4 优先级、过期建议、串行回写和采纳。按锁定版 View 决定提示位置，按 M3 §3.3 写助手元数据 |
| `statusbar_test.go` 的 `TestRenderStatusBar_*`、`TestStatusBar_*`、`summary_test.go` 的 `TestExitTiming_*`、`TestRenderExitSummary_*`、`view_test.go` 的 `TestRenderTurnFooter_*` | Task 9 · S1。上游 ctx 合计 prompt 和 completion，M3 §1 明确仅取最近轮 prompt。费用以 Rust Ledger 和 Tracker 为准 |
| `docs/pitfalls.md`、`run.go`、`update.go`、`view.go` 的 Inline、回放、时钟、尾行和恢复场景 | Task 10、11 · R2 和完整门禁。M3.5 负责真实终端、命令、信号及根 CLI 验收 |

## Review Status

- 状态：已通过（已冻结）
- 计划基线：正文第 1–175 行（含末行 LF）SHA-256 `e094b2997a9da1fb83db9b90fbd74523fcf067bf3b06d7a022902470f3d64f97`。排除本节、后续实施覆盖和进度标记。对照冻结原文时将勾选框还原为空。
- 本次阶段：完整评审
- 常规预算：完整评审 2/3，首次增量评审 0/2
- 后续阶段及本次实际轮次：按用户明确指令追加完整评审 2/3。第一轮重核 C1–C4、锁定源码、Rust 接口和验收映射。第二轮复核提交与回写顺序、输入隔离、流尾及终端生命周期、依赖与阶段边界。冻结正文摘要一致，未发现新增 P0/P1 或需延后 P2。
- 评审基线：Rust `a794b8230d308ab0fc53874f8bd1c369abc4fd61`，本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。依据 §0 所列契约、`internal/tui/`、`cmd/seek/main.go`、同包测试与 §5 所列设计锚点。
- 功能覆盖：§5 行为覆盖表对应 M3.3 C1–C4 与 Task 1–11。按 D21 和阶段契约明确分块、恢复计数、键位优先级和 ctx 口径。真实宿主与命令交互归 Plan 5，编排能力归 M4。
- 完整评审覆盖及复核：已完成。静态核对任务顺序、接口、依赖、跨层状态、异常与恢复、输入输出、旧数据隔离、Rust 验收方案及本地引用。第二轮复核已修正项及关联用例，未执行构建或测试。
- 已解决 P0/P1
  - P1-01　Task 1、9 的历史重建可能把父历史计入子会话。依据 M3 §3.3、M2 Schema §2.2 和 `session.rs` 的子会话初始化，R1/S1 明确显式零值和新增一轮后的预期。
  - P1-02　Task 2、10 的探测半包不能由 `loop_driver.rs` 的已解码按键恢复。第二轮明确唯一读线程在常规事件解析前完成有界字节交接，V1/R2 核对相邻输入、启动握手和失败回收。
  - P1-03　Task 4 在末个 delta 恰好提交全部正文时可能遗漏已展开思考。对照 `chunk_test.go` 和 `view.go`，V3 补齐开关组合、一次提交及无空标签。
  - P1-04　Task 5–6 的粘贴可能跨录入态误投。I1/I2 按接收方及激活代次核对直接粘贴、异步返回和密钥隔离。
  - P1-05　Task 7 漏掉顶层菜单开闭条件与精确标准名优先。按 `update_menu.go:241`、`update_key.go` 补齐 I3 的退格重开和短名碰撞。
  - P1-06　Task 7、10 的扫描可能在取消后继续遍历。I3/R2 按遍历阶段检查停止与回收，覆盖全忽略目录。
  - P1-07　Task 8 的建议回写可能与下一轮并发。按 `session.rs:697–743` 补齐串行提交与完成后复核，I4 覆盖回写时提交、切换及退出。
  - P1-08　Task 10 原本可能把零尺寸下的 `Ok(())` 当成写入成功。按 `terminal.rs` 的现有返回行为区分暂缓和确认，R2 覆盖检查后归零再恢复。
- 未解决 P0/P1：无
- 延后 P2：无
- 最终开工结论：具备开工条件

## 实施覆盖与本地验证

本次在 macOS arm64、Rust 1.90.0 上实施。Rust 基线 `a794b82`，本地 Seek 锁定版本和源码场景见 §5。以下按同一组锚点记录实际测试，均使用 Rust 自有数据和替身。

| 验收 | 实现与实际测试 | 本地结果 |
| --- | --- | --- |
| R1 | `model/msg/update/ports`，`contracts::inherited_history_does_not_inflate_explicit_session_counts`、`runtime::stale_preparation_cannot_start_another_turn` | 通过 |
| V1 | `styles/probe/banner`，`render::response_detection_keeps_adjacent_utf8_and_ignores_late_color`、`theme_contrast_follows_upstream_grayscale_roles`、`banner_reveals_letters_in_five_frames_at_55_columns` | 通过 |
| V2 | `render/replay`，`replay::replay_shares_live_renderers_and_indexes_calls_per_assistant`、`render::skill_failures_keep_multiple_diffs_and_style_additions`、`markdown_spike` | 通过 |
| V3 | `agent_stream/terminal`，`stream::open_fence_defers_at_soft_limit_and_reopens_after_hard_limit`、`threshold_keeps_final_reasoning_after_body_already_committed`、`tool_streams_keep_independent_pending_tails_and_end_once`、`plan_events_transition_without_running_authorization_again` | 通过 |
| I1 | `input/key_handler/keynorm/keylog`，`interaction::keymap_reload_reads_arbitrate_root_and_buffers_warnings`、`steer_beats_queue_and_esc_revokes_preapproval_and_restores_the_queue`、`input::keylog_appends_raw_keys_in_order_and_protects_data_root` | 通过 |
| I2 | `paste/input/clipimage`，`interaction::clipboard_and_bracketed_pastes_keep_request_order`、`stale_capture_is_discarded_after_reopening_the_same_editor`、`runtime::failed_attachment_preparation_restores_structured_path_and_rejects_repeated_results`、`clipimage` | 通过 |
| I3 | `filepicker/key_handler`，`input::scan_skips_hidden_and_ignored_names_and_stops_on_cancel`、`command_exact_name_beats_an_earlier_longer_name`、`interaction::stale_scan_is_discarded_and_accepting_a_current_path_does_not_submit` | 通过 |
| I4 | `placeholder/update/run`，`suggestions::editing_then_clearing_and_wrong_versions_invalidate_predictions`、`switch_and_quit_wait_for_a_write`、`runtime::slow_prediction_write_allows_redraw_but_serializes_prompt_and_exit` | 通过 |
| S1 | `statusbar/summary`，`status::accounting_is_read_only_and_compaction_only_resets_recent_context`、`throughput_excludes_tools_and_resumed_completion`、`crossing_a_minute_preserves_the_stream_estimate_and_completed_plan_count` | 通过 |
| R2 | `run/layout/loop_driver/terminal`，`runtime::queue_dispatches_latest_after_idle_and_stop_cancels_second`、`reader_pauses_until_replay_and_raw_mode_and_joins_on_startup_errors`、`failing_draw_restores_after_releasing_backpressured_reader`、`zero_size_and_width_change_do_not_acknowledge_unwritten_scrollback`、`no_save_rejects_logs_under_all_three_roots_and_preserves_legacy_decoys`、`inline_loop` | 通过 |

- 手工检查 `tests/snapshots/frames__{dark,light}_{40,80,120}.snap` 六份快照。40 列使用紧凑品牌，80 和 120 列显示完整字模。逐组检查欢迎、实时工具、思考、菜单、输入光标、状态及已提交 Markdown 与 diff 的行序。两主题文字一致，样式和颜色由单元格及对比度断言单独检查。
- 本地 `cargo test --locked -p arbitrate-tui -- -q` 共 106 项通过、0 失败、0 忽略。另跑 `session_runtime` 26 项、`m2_headless` 5 项、默认与全特性 `dependency_graph` 各 9 项通过。仅启用 Unix 下现有 rustix 的 termios 与 event，锁文件、冻结资产和根 CLI 不变。
- 本阶段库入口和测试均使用注入端口。实际 SessionRuntime 宿主、根 CLI、完整命令和模态、真机终端联调仍归 Plan 5。本地执行记录不替代独立代码评审、三平台原生 CI、归档或合并签收。
- 工作区 `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` 通过。沙箱内 HTTP fixture 绑定 localhost 报 PermissionDenied，首次全量测试在根库失败。在允许回环端口的本机环境以相同 `cargo test --workspace --locked -- -q` 重跑，退出码 0。按未过滤的测试汇总计 1,541 通过、0 失败、7 忽略，排除嵌套运行的过滤报告。忽略项为升级子进程入口、fixture 清单与 Unicode 表重建、四项需凭据的手动在线验证。
- 本地实施指纹为 `7c3a29f0b9d004e595db63680566701b5d063b8c671aa51d2ef0f2f439fdcb13`。在未暂存工作区对照基线执行 `git ls-files -m -o --exclude-standard -- crates/arbitrate-tui | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256`，涵盖 7 个修改文件及 36 个新增文件，不包含本文档。未提交或推送，尚无三平台 CI 结果。
