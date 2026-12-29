# M4 Plan 6 — 调度接线与阶段验收

**目标** 让用户通过 `arbitrate cron` 和系统调度器启动普通任务、目标循环和并行任务，支持一次性唤醒、外部文件触发、桌面和移动推送。在同一份验收记录中核实 Plan 4 与 Plan 5 合并后的功能完整度，并交付 M4 收口证据。

## 1. 基线与范围

- 从[迁移表 §3.3](../../MIGRATION.md)进入 [M4 §2–4](../../plans/m4-orchestration.md)。Rust 基线 `c79b47060b3644268708522c4575dbd4dbd16b15` 已含 [Plan 4](2026-12-27-m4-plan4-goal-autopilot.md)（PR #33，合并 `d637709`）与 [Plan 5](2026-12-27-m4-plan5-routines-wakeup.md)（PR #32，合并 `c79b470`）。签收按 Git 历史及两份归档核实，迁移表中 Plan 5 的待合并标记在 T8 补记。
- 按[总纲](../../seek-rust-rewrite-plan.md)约束 1–14、[决策](../../DECISIONS.md)、[CLI 审计](../../cli-source-audit.md)、[Schema](../../m2-state-schema.md)、[M3 §3.3](../../plans/m3-tui.md#33-核心跨层-trait-与模块接口)与[延后清单](../../deferred.md)执行。每台设备优先从 `UPSTREAM-REFERENCE.local.txt`、其次从 [UPSTREAM-REFERENCE.txt](../../../UPSTREAM-REFERENCE.txt) 定位本地 Seek，静态查阅锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 的源码、同包测试、配置和设计。缺仓库或提交即停止开发，请开发者补齐路径与对象。§3 上游包默认相对 `internal/`。
- 仅用 Rust 和已有依赖。按[依赖图](../../../tests/dependency_graph.rs)保持 core 无网络和 UI、state 无网络和 Tokio，tools 承接调度与推送，agent 承接编排，根 CLI 负责装配。检查直接及传递依赖、构建脚本、生成器、测试、CI、安装、发布和运行入口，禁止引入 Go 源码、编译、工具链、模块、FFI 或历史产物。禁止从上游运行结果生成期望值。
- 保留 `SEEK_*`、DeepSeek、公开协议和冻结的 Web 前端、LICENSE、NOTICE 原始字节。默认 `~/.arbitrate`，尊重显式 `SEEK_HOME`、`SEEK_SESSIONS_DIR` 和项目 `.arbitrate`。禁止发现、读写、转换、导入或迁移旧目录、配置和记录。沿用 Plan 5 的 Rust v1 任务与运行记录、公开 trigger/env 契约。活动命令统一为 `arbitrate`。
- 本次不扩展调度表达式、常驻进程、Web/SSE、ACP 或真实语音。Web/SSE、ACP 和真实语音按 M5 分工交接。M3 已登记的真实终端手测独立保留，M4 调度器实测按 T8 单列。

## 2. 实施任务

依次核实 T1、完成 T2，再接 T3–T6，T7 汇合五条生产路径，T8 收口。每项先按 §3 写能区分缺失行为的 Rust 用例，再实现并回填实际结果。下文 `routines/` 指 `crates/arbitrate-tools/src/routines/`，根测试位于 `tests/`。各项定向命令只跑本次受影响目标，共用回归与门禁见 §4。

### T1　独立核查 Plan 4 与 Plan 5 的双向接口和功能完整度

- [x] 对照两份计划 §3、[Plan 4 归档](../../archive/m4-plan4-goal-autopilot/README.md)、[Plan 5 归档](../../archive/m4-plan5-routines-wakeup/README.md)，分别核对实现 `d99b86b`、`199127d` 到合并基线的差异。沿调用方与被调用方各走一次，关注并行期间改动的入口、参数、权限、报告、调度回执和取消。逐项在 §3 的 I1–I4 记录声明位置、生产调用位置、用例与结论。已满足项复用证据，缺接线项落实到后续任务，发现已承诺但落空的行为在本计划修复并补回归。跨越已确认契约的变化先报告影响。
- [x] 已核对合并差异，Plan 4 实现至基线的 `src/cli`、`arbitrate-agent` 和 `arbitrate-tui`，以及 Plan 5 实现至基线的 `routines/` 和 `tools/wakeup.rs` 均无文件内容变化。T7 再用真实进程验证以下接点。没有发现必须由 Plan 5 直接实现的 Plan 4 trait。不得为接通通知引入 tools → agent 的反向依赖。

| 核查项 | 合并基线上的生产者与消费者 | 补齐和判定 |
| --- | --- | --- |
| I1　Plan 5 调用 Plan 4 | [subprocess.rs](../../../crates/arbitrate-tools/src/routines/subprocess.rs) 构造 argv，[tick.rs](../../../crates/arbitrate-tools/src/routines/tick.rs) 解析当前可执行文件。[根分发](../../../src/cli/mod.rs)、Flags 和 [Request](../../../src/cli/unattended.rs) 已接收位置命令。 | 调用边界是进程。普通任务为 `-p <prompt> --no-save --no-cron-tick [--yolo]`，另外两种为 `--no-cron-tick goal run <prompt>`、`--no-cron-tick autopilot run <prompt>`。提示词保持单参数，传递 cwd、继承环境与 cron/env。T3、T5、T7 证明三者均可达且不递归。 |
| I2　Plan 4 预留给宿主 | agent 的 `Notification {event,title,body}` 经 [Host.notifier](../../../src/cli/headless.rs) 异步交付。生产默认无回调。Plan 5 的 [WebhookDispatcher](../../../crates/arbitrate-tools/src/routines/notify.rs) 当前是同步三参数闭包。 | 两者均需 T2 的推送服务与 T5 的宿主适配。保留注入优先、报告形成后一次交付、交付错误不改报告。T6 的交互通知独立。Plan 5 的 SpeakerDispatcher 保留给 M5。 |
| I3　报告与进程结果 | Plan 4 输出工作报告，Plan 5 依退出状态记账。两个驱动内部总时限 30 分钟，外层 `run_one` 或 tick 另有进程时限。 | T3、T7 分别断言工作结果、进程退出码、父记录和事件。禁止解析人类报告反推进程状态。外层先杀进程时允许没有工作报告，验证进程树回收、计次、重启和锁释放。 |
| I4　能力、权限与生命周期 | Plan 4 对无人值守入口施加 Yolo、命令守卫及工作树隔离。Plan 5 提供 WakeupTool、可选通知槽与取消信号，尚缺生产注册和自动 tick。 | T4–T7 验证普通任务可选 Yolo、goal/autopilot 的既有守卫、白名单与子表、无盘、信任和取消。记录普通子代理与专用 Fleet 的实际工具集，检查有无新增绕过隔离的路径。 |

- [x] 定向复核现有边界用例 `cargo test -p arbitrate-tools --locked --test routines_subprocess -- -q`、`cargo test --locked --test cli_unattended -- -q`。这两组各自通过仍需 T7 的交叉证据。

### T2　提供可等待的推送服务与平台通知

- [x] 在 `routines/{notify,webhook,feishu_bot}.rs` 复用 core 的 `Config.push_webhooks`、`PushWebhook` 和已有 reqwest/rustls、Tokio、serde_json。按同一份配置构造可共享服务。无有效目标返回空槽。普通装配逐项丢弃无效目标并脱敏告警，坏目标不影响其他订阅。配置读取失败在主动 check 中报错，普通运行仅警告并禁用推送。在 `run_with` 丢弃配置加载错误前保留可脱敏的诊断。推送用独立客户端，禁止携带模型认证和会话头。日志不含密钥、令牌、完整含密 URL、响应正文或原始敏感配置。
- [x] 将 WebhookDispatcher 改为接收自有 event/title/body 并返回可等待的 `Send` future，取消由适配器捕获。同步调整 TickOptions、tick、trigger、测试替身和所有调用点。保留 OS → Webhook → Speaker 的次序与逐通道异常隔离，异步回调用受管任务捕获 panic 并等待，阻塞平台调用在阻塞池内。显式短命令正常退出前等待派发完成，宿主关闭时取消网络和重试。子进程超时与推送取消分域，仍可投递 killed。不得在当前线程运行时嵌套 block_on。
- [x] 保留 Plan 5 触发点。周期和手动任务在运行终态落盘、尝试 mark_run 后派发 `cron.completed/failed/killed`，触发文件按已有终态发 `trigger.completed/failed/killed`。构造失败、无法建记录、启动失败等现有提前返回路径按内核既有规则计次或保留触发文件，不追加虚假完成事件。Job.notify 的 always/on_failure/never 仅控制桌面，trigger 始终尝试桌面。Webhook 和 Speaker 各自独立，回调报错或 panic 不改记录、不挡后续通道。保留无语音默认值和可注入回调。
- [x] 在生产 TickOptions 显式传入平台 Notifier，测试默认使用替身。macOS 以固定脚本和独立 argv 调用 osascript，Linux 在 DISPLAY 或 WAYLAND_DISPLAY 存在且非空时调用 notify-send，隔离选项和正文。均不拼接 shell，标题与正文按 256/4096 字节安全截断并提示省略，5 秒超时后终止并回收。无图形 Linux、Windows 及其他平台安静跳过。命令缺失、失败和超时只告警。
- [x] Webhook 仅允许带 host 的 HTTP(S)，允许用户指定 LAN 和回环（M4 §3.4，独立于 webfetch D14）。空格式用 raw，空 events 订阅全部，其余精确匹配。并发投递所有命中目标并等待，单次请求含响应读取限 5 秒。普通投递传输失败或 5xx 最多再试一次，4xx、构造失败和取消不重试。测试 probe 忽略订阅，普通目标只 POST 一次，事件 `test`，标题 `arbitrate webhook test`，飞书走机器人发送路径。普通 HTTP 目标以最终状态码低于 400 为成功，probe 至少 400 时报错。飞书 probe 发送测试正文，常规推送按下述规则合并标题和正文。
- [x] raw 为 JSON 的 event/title/body，ntfy 用纯文本 body 和 Title/Tags 头，Slack 的 text 为标题换行加正文，Discord 的 content 将标题加双星号后换行接正文。template 按锁定规则对 `{{title}}`、`{{body}}`、`{{event}}` 进行 JSON 字符串转义和替换，校验渲染后 JSON，覆盖引号、换行、Unicode、重复占位及无效模板。启动时拒绝空模板。
- [x] 飞书忽略 URL，校验非空 app_id、app_secret、receive_id 和 receive_id_type（缺省 chat_id，另含 open_id/user_id/union_id/email）。固定官方 open-apis 基址，先 POST `/auth/v3/tenant_access_token/internal`，再 Bearer POST `/im/v1/messages?receive_id_type=…`。外层 receive_id、msg_type=text、content 为内层 text 对象的 JSON 字符串。正常推送合并标题与正文，处理空项，按 140 KiB 含 `…(truncated)` 后缀安全截断。HTTP 成功还要检查业务 code、非空 token、正 expire。相同应用在服务内共享内存缓存，提前 5 分钟刷新，并发只刷新一次。取 token 失败返回，消息 5xx 复用 token，传输失败或业务码 99991663/64/68/71/72 使所用 token 失效并刷新，所有消息重试共用一次额度。旧响应不得清掉更新后的 token。普通 4xx、其他业务错及取消直接结束。测试才注入回环基址。
- [x] 定向执行 `cargo test -p arbitrate-tools --locked --test routines_notify --test routines_webhook --test routines_feishu --test routines_tick --test routines_trigger -- -q`。前三个为新增目标，覆盖平台命令替身、挂起与取消、坏目标隔离、跨目标并发、缓存竞争、精确请求体与失败次数。

### T3　接通 cron 子命令和本次运行回执

- [x] 在 `src/cli/{mod,help,subcommands/mod,subcommands/cron}.rs` 将首参数 cron 从 stub 移到预分发，沿用现有 FlagParser 和写入器。根帮助移除 cron 的 planned 标记。先于 provider、交互、信任、PATH 提示、stdin 及启动 tick 返回。直接入口无需模型密钥，真正执行的模型任务自行验证。前置全局 flag 不重排为 cron，`-no-cron-tick` 只控制普通启动。保留单/双横线、赋值、重复标量取末值、首位置词停止、`--` 及布尔语义。更新 `cli_scaffold` 的 stub 断言，保留 keys/serve 和 [fixture](../../../tests/fixtures/cli-subcommands.json) 的六个叶子、两个组。
- [x] 组级裸命令、help、-h、--help 输出帮助到 stdout，退出 0。未知动词、叶子帮助和参数错误走 stderr、退出 1，保留解析器的用法提示和错误层次。config 默认 check，仅首个非横线词选子命令，`config -h` 进 check，`config help` 报错。list、tick、check 保留忽略尾位置词的语义。核对 CLI 审计 J8/J16，覆盖帮助中未列出的已注册参数。

| 命令 | 实施与验收 |
| --- | --- |
| `create` | 九个 flag 为 `--name`（缺省 cron- 加 new_run_id）、`--at`（@daily）、`--cwd`（缺省用户 home，解析不到留空）、`--max-runs`（0 无限，按 Rust u32 做范围检查）、`--no-yolo`（普通任务默认 yolo）、`--notify`（默认 always，另有 on_failure、never）、`--force`、`--goal`、`--autopilot`。依次校验后两者互斥、位置词空格拼接并 trim 后非空、表达式、通知策略、名称。复用 Store.create，重名需 force 并保留既有历史字段，回执 next run 后显示表达式。 |
| `list` / `ls` | 空表给出创建示例。非空列 NAME/SCHEDULE/NEXT_RUN/LAST/RUNS/PROMPT，沿用 20/14/20/10/5/60 宽度与截断，UTF-8 不拆字符。下次运行显示 UTC 或短横线。`--json` 空集输出 `null\n`，非空为两空格缩进数组。按 job.go 的输出字段投影，schedule 展平，时间用 RFC3339 UTC，保留可选字段省略语义。只实现输出，持久化继续使用 v1 和 i64，不增加任何旧数据读写器。 |
| `delete` / `rm` | 恰好一个 name，成功报告删除，缺失任务、错误名称、存储损坏明确报错。 |
| `run` | 恰好一个 name，独占 `--timeout`，复用父模块 duration_nanos 保留亚秒，缺省或非正值回退 30 分钟。先打印 running，绕过全局锁、遵守单任务锁。调用错误走 stderr/1，已经返回运行终态的 failed/killed 与 completed 均按回执 stdout/0。 |
| `tick` | 复用全局非阻塞锁、单任务锁、并发、触发和 GC。默认锁占用或空闲静默，`--verbose` 分别说明跳过或 considered/none due。按 TickResult.fired 打印单复数摘要，触发文件独立计数。 |
| `config check` | 直接读取 Rust config，缺配置按空态，显式坏版本或解码错误报错。默认离线只校验格式和非飞书 URL。加 `--probe` 后逐项发送测试，模板渲染与飞书字段在发送路径校验。每项 stdout ✓/✗，标明序号、格式与脱敏目标，单项失败继续。无目标友好提示或全部成功汇总退出 0，任一失败 stderr 汇总失败数/总数并退出 1。 |

- [x] 在 `routines/tick.rs` 让 `mark_run_blocking` 保留 `MarkRunOutcome::Updated/Deleted` 或错误，贯通所有提前失败与正常终态到手动运行的详细回执。可新增详细入口，原 `run_one` 投影回原类型，两条路径共享同一执行逻辑。修正 `run_job_locked` 把文件锁 I/O 错和阻塞任务 join 错一并折为 SkippedLockHeld 的歧义。只有实际占锁才提示跳过并退出 0。手动调用锁打开或 join 错为调用失败，stderr/1。两者均不启动、不计次。批量 tick 单项故障保留诊断并继续其他任务。只以本次 Deleted 显示自删，其他已记账结果显示本次 status、可选 error、run id。写回失败保留执行结果并给出明确 stderr 告警，不报告已删除或已记账。禁止以事后 get 失败推断自删。为防止扫描后手动运行已完成而旧 tick 重复启动一次性任务，拿到单任务锁后以可取消方式重新核实快照，已删、已结算或定义变化时不执行旧任务。手动入口在锁内读当前定义，仍可提前执行。结算在 Store 写锁内对照启动快照，遇删除或同名不同定义只告警并保留本次回执，禁止覆盖新任务。用屏障安排扫描后手动先完成以及子进程在途时同名改写，断言次数和持久化内容。另覆盖结算后同名任务被替换、损坏、缺失、不可用锁路径及 max_runs 大于 1。
- [x] 显式 run/tick 与 T5 共用 `src/cli/cron_host.rs` 的 Paths、Store、推送和 TickOptions 装配，配置检查与普通装配分开。当前 `headless::run` 的信号监听不覆盖预分发。提取可共享的信号作用域，为显式 run/tick 和主动 probe 传入 CancelSignal。首次信号停止新工作、等待在途运行与终态结算、回收网络和监听任务，第二次沿用强退规则。tick 取消返回带部分结果的错误，手动 run 已有终态按本次回执报告，启动前取消作为调用错误。测试启动前取消、执行中取消及正常退出后的监听收尾。定向执行 `cargo test --locked --test cli_cron --test cli_scaffold --test cli_contract --test cli_pathprompt -- -q`，另复核受影响的 `routines_tick`、`routines_store`。新增 cli_cron 逐条断言 stdout、stderr、退出码和副作用。

### T4　注册一次性唤醒并收紧能力边界

- [x] 从 `crates/arbitrate-agent/src/session.rs` 的 SessionBuilder 向 `crates/arbitrate-tools/src/tools/session.rs` 传递可选 `Arc<routines::store::Store>`，绑定 `Paths::cron_jobs()`。扩展 DynamicSessionSlots 并同步构造点。仅有盘且有 Store 时在授权名采集、白名单与 wire 前注册 `WakeupTool`。可预判的路径不可用给出诊断并省略能力，构造 Store 是惰性的，禁止写探针。登记时延迟遇到的 I/O 错误走既有 store_error。关闭启动 tick 仍可登记。
- [x] 保存会话的完整静态逻辑集合从 27 到 28，实际可用性仍受 provider、会话与宿主条件限制。四保留名继续拒绝预注入，保留 `mcptool/bridge.rs` 的 NoPrefix 防冒充。缺失工具 `-tools` 报未知并返回 2。保存与恢复时记录实际最终白名单，变化沿用警告。普通子表按父表实际内置名与模板交集传递已授权的 Store。`assemble_child` 目前用空动态槽，需从父 SessionTools 定向传递唤醒槽，禁止复制整组槽或从路径自行创建。验证交集允许、模板排除、父白名单排除和子策略拒绝。按 M4 §3.3 隔离边界，在 `subagent/runner.rs` 的 AUTOPILOT_EXCLUDED 中明确排除跨工作树持久写入的唤醒能力，用 `run_autopilot` 选择的 `general-purpose` 定义请求该能力，断言 Fleet 子表仍不可见。
- [x] 保留非只读、PlanAnalyze 注册表分发及直调均拒绝。无盘不注册、不扫描、不启动、不读徽章。按 D10 对空目录和预置受信任数据分别快照三处目录，已有任务含到期项及 trigger，证实未执行且字节不变，同时保持 hooks、MCP、OpenCode 正例。显式 `cron` 独立于会话。旧目录和旧记录放诱饵，验证零发现、零回退。
- [x] 复核 `delay_seconds` 60–86400、提示词 32 KiB、返回线格式、一次运行上限及失败消耗规则。启动前已经取消时不启动、不产生记录、不计次、不派发。定向执行 `cargo test -p arbitrate-tools --locked --test dynamic_slots --test registry_mcp --test wakeup_tool -- -q`、`cargo test --locked --test cli_tools_whitelist --test cli_session_nosave --test cli_subagent -- -q`，T7 补真实派发与重启。

### T5　普通启动 tick 和无人值守通知

- [x] 在 `headless::execute` 成功建会话、完成启动恢复后，进入 request、TUI、普通输出三个分支前统一装配。将后续分支收束在可等待的宿主作用域中。已取消、预分发、短路命令、ACP、autopilot、`--no-save`、`-no-cron-tick` 跳过自动 tick。普通交互、`-p`、`-json` 和直接 goal 默认允许一次。不得因刷新徽章再次 tick，所有调度子进程沿用 I1 参数。以独立可观察的启动次数证明门控，避免全局锁掩盖递归。
- [x] 在当前线程 Tokio 上持有独立的取消源和 JoinHandle。进程信号、正常返回及错误返回均取消并等待自动任务。Esc 仅影响当前交互轮。停止准入、回收已启动的子树、排空管道、终态写入及 mark_run、释放任务锁和全局锁，等待通知清理。禁止直接 abort 或丢弃执行任务。自动调度异常只到 stderr，正常关闭取消静默，前台报告、退出码和 NDJSON 不受影响。
- [x] 处理 `Store::list` 内部 RwLock 与 `jobs.jsonl.lock` 阻塞等待。为启动 tick、显式 tick、手动 run 的执行前查询以及徽章提供只读 try 路径，保留原有防链接检查、文件缺失与损坏语义。遇竞争释放已取的锁，扫描与手动查询按 CancelSignal 可取消退避，徽章等下次刷新。分别在持有外部写锁时取消 run 和 tick，要求无子进程、无计次并释放全局锁。不得遗留阻塞线程。已经开始的写结算保证原子性，覆盖持锁后解除竞争并只计一次。显式 list 仍严格读取。
- [x] 用 T2 的服务把 `Notification` 适配到 Host.notifier，有显式宿主回调优先，绝不双发。直接 goal/autopilot 和调度子进程均使用各自生效配置，`--no-cron-tick` 只关启动扫描。保持 Plan 4 既有事件、标题和正文。无报告不发，报告交付失败不改 stdout 和退出码。阈值仅用于交互轮。
- [x] 新增 `tests/cli_cron_startup.rs`，使用锁、通道、屏障或回环请求确认启动、取消及回收时序。定向执行 `cargo test --locked --test cli_cron_startup --test cli_json_ndjson --test cli_unattended -- -q` 及 `cargo test -p arbitrate-tools --locked --test routines_flock --test routines_store --test routines_tick -- -q`。覆盖长运行、关停竞争、启动故障、无到期时触发及 GC，不靠固定睡眠断言。

### T6　TUI 调度徽章与交互通知

- [x] `src/cli/{headless,tui_host}.rs` 传递 Store、通知服务和 `Config::session_notify_seconds_or_default()`。在 `crates/arbitrate-tui/src/{ports,run,update,statusbar}.rs` 通过 `M4Slots.cron` 连接 CronBadgeProvider 和 Status.cron。启动及运行中限频、同一时刻至多一次异步只读刷新，渲染只取内存快照。正数显示 `cron N`，零、不可用和读失败隐藏，竞争时可沿用上次值。覆盖外部创建、删除、唤醒登记、一次性任务消失与损坏后恢复。不得阻塞帧、污染聊天记录或挪用后台子代理通知，退出回收刷新任务。
- [x] 将 SessionNotifier 的 session_id/summary 占位扩为携带会话标识、结构化 Notification 及取消信号的异步端口，保留可空注入。以 `Msg::Started` 成功进入 Streaming 为起点，绑定会话、轮次、单调时钟和最近提交提示。`StreamEnded` 经 wait_idle/sync 到 Idle 或 IdleSynced，在清掉计时、重置 interrupted、发队列或目标续轮前消费一次快照。通知 effect 必须在 idle 的 deferred 提前返回前生成。给异步 wait_idle 回执附带发起时的会话和轮次标识，匹配后才消费，避免 AgentEnd 和 Idle 双发，丢弃过期、重复、切换会话及未真正开始的消息。
- [x] 仅在回调存在、阈值为正、耗时达到阈值且未 Esc 中断时发 `session.completed`。默认 60 秒，0 或负数关闭。按上游 sessionNotifyCmd 判定，非 Esc 错误轮到达有效收尾时同样受时长门控。标题为 `arbitrate: task finished in <时长>`，先用实际时长判断再四舍五入到秒并格式化。正文为 `Task: ` 加最近提交首行 trim 后最多 160 个 Unicode 字符，过长取 159 加省略号，无历史用 `Your arbitrate task finished.`。交互 `/goal` 仍属交互轮。通知 effect 由宿主任务池处理，保持 UI 可操作，退出取消并回收。
- [x] 用注入时钟覆盖 59/60 秒、自定义阈值、禁用、Esc、错误轮、队列、目标续轮、会话切换、重复收尾、Unicode 与慢接收端。定向执行 `cargo test -p arbitrate-tui --locked --test contracts --test inline_loop --test status --test goal -- -q` 及 `cargo test --locked --test cli_tui -- -q`。补实际宿主从配置到回环接收端的筛选断言。

### T7　五条生产路径与并行开发后的联调签收

- [x] 新增 `tests/cli_cron_integration.rs`。用实际 `CARGO_BIN_EXE_arbitrate` 验证入口分发、无凭据、损坏、无网络和失败子进程。成功模型路径复用 `tests/support/{host,mock_http}.rs` 的隔离与回环能力。另设根包 `[[test]]` 目标 `cron_process`（`tests/cron_process.rs`，`harness = false`）承载父子进程联调，避免 `current_exe()` 指向 libtest 后将产品 argv 当成测试选项。该目标默认运行断言，仅测试程序在自身的子进程标记下将原始 argv 交给共享根分发。提取共享分发函数，由 `run_process` 传默认宿主，测试入口显式传入替身。测试程序自行消费 Cargo 的 `-q` 等参数，分离测试控制与产品 argv，保留生产解析、Store、默认 subprocess、进程树、SessionBuilder、驱动和回调装配，仅开放显式宿主注入端点、时钟、平台命令替身等缝隙。不得在产品中读取测试环境开关或新增测试子命令。同步更新 Host 的显式构造点。无外网、不弹系统通知、不访问用户真实配置。
- [x] 父子进程使用隔离 HOME/USERPROFILE、Rust 配置、回环模型与推送、含空格路径、临时带首提交 Git 仓库及本地作者。关闭外部目录刷新，使用合成密钥。产品二进制的故障样本用 `--notify never`，无订阅，显式清空所有真实供应商凭据，触发正例由平台通知替身承接。以本次 run_id 关联运行记录和唯一任务标记，逐次核对 argv、cwd、env、stdout/stderr、退出状态与回环请求。每条路至少一次通过真实 CLI，显式 run、显式 tick、启动 tick 均有正例。普通成功投递按逻辑事件计一次，传输重试次数另验。

| 路径 | 交叉验收 |
| --- | --- |
| 普通任务 | 创建、重启列出、手动运行与到期触发、删除。覆盖中文、多词、前导横线、无 stdin、可选 yolo、无盘子会话和有效 cwd。`--no-yolo` 仅控制普通子进程，两个位置入口仍按 M4 §3.3 使用其运行时偏好并保留用户持久化偏好。cron/env 覆盖宿主合成值，Windows 键名大小写与 Unix 区分，读取或解析失败不启动。显式 tick 与手动争锁只执行一次。普通前导横线词与整参数恰为 `-h`/`--help` 分开验证，后者按根 `help_requested` 的既有扁平预扫描短路，不用作模型成功样本。 |
| goal | 检查有盘工作轮写入与恢复、守卫、达标和停滞，分别发 `goal.completed`、`goal.stopped`。已形成报告退出 0 时父进程均为 `cron.completed`。另验直接无盘 goal 无启动 tick。 |
| autopilot | 验证有盘 Git、独立工作树、局部失败、全失败、零任务与报告。仅非空全部失败发 `autopilot.failed`，其余报告发 `autopilot.completed`。形成报告退出 0 时父进程记录 completed。非 Git、空 HEAD、提供方或拆分失败且未形成报告时子进程非零，仅父进程发 `cron.failed`。不自动合并或推送。 |
| 唤醒 | 从保存会话的真实工具派发登记，自含提示在重启后按注入时钟到期，由新进程执行一次。锁冲突不消耗，成功、失败、超时、取消及构造/建记录失败均按 mark_run 成功与否核实计次和移除，再 tick 不重复已删除任务。 |
| 外部触发 | 无到期任务也检查 trigger 与 GC。合法 trigger 以普通无盘、yolo、禁止自动 tick 的子进程执行。覆盖 trigger_id、prompt、project_root、created_at、ttl_minutes、未来 mtime、1 秒静置、TTL 边界、隔离坏文件及消费后删除。核对运行记录和 trigger 事件，不写周期表。坏文件不阻塞其他合法任务，清理不删除锁文件。 |

- [x] 通配订阅可收到子报告和父调度终态各一次，精确订阅只收到对应事件。分别断言订阅为空、仅工作报告、仅调度、无订阅目标、桌面 never、投递失败、外层超时先于报告和进程级取消。内外时限相同时不假定胜者，使用同步点控制先后。联调如发现 I1–I4 漏接，修正负责模块并复测两端。禁止以单侧 mock、参数快照或两个 PR 的历史绿灯代替本项。
- [x] 定向执行 `cargo test --locked --test cli_cron_integration --test cron_process -- -q`，以及 `cargo test -p arbitrate-agent --locked --test goal --test autopilot --test autopilot_fleet --test session_runtime --test subagent -- -q`。核对 Plan 1–3 的工作树、前后台子代理、恢复、权限、审计与关停回归，完整目标由 §4 覆盖。

### T8　三平台交付、冷启动预算与 M4 收口

- [x] 在仓库 `templates/cron/` 提供可渲染的 plist、service/timer 和 Windows 任务注册模板。在活动文档 `docs/guide-cron.md` 放入可直接采用的三平台配置、绝对路径与参数边界、每分钟触发、用户与 home、查询、日志、停用及删除步骤。同步 `docs/guide-webhooks.md` 的事件来源、过滤示例、模板、飞书 IM 机器人、probe 真实发送及密钥保护。说明 UTC、纯 std 五字段（月日与星期同时满足，星期 0–6）、别名、@every 最短一分钟、默认 yolo、工作目录、无常驻进程、启动开关、锁与存储。给出公开 trigger 示例及 `~/.arbitrate/cron/env` 覆盖规则，Windows 用用户目录等价路径。不依赖 shell 展开。停用系统任务与删除用户数据分开。
- [x] macOS 用户 LaunchAgent 使用 com.arbitrate.cron、三个 ProgramArguments、StartInterval=60、RunAtLoad。Linux 用户 oneshot service 配 timer，ExecStart 指向绝对程序路径及 cron tick，OnBootSec=1min、OnUnitActiveSec=1min、WantedBy=timers.target。Windows Task Scheduler 分离 exe 与 `cron tick` 参数，每分钟一次，支持路径含空格。示例不写入真实凭据。
- [x] 新增 `tests/cron_templates.rs`，使用合成路径渲染实际文件，检查转义、结构、可执行路径、参数、分钟周期和启停配对。各原生 CI 经 Rust 测试调用对应只读语法校验（macOS plutil、Linux systemd-analyze verify、Windows PowerShell 解析器），不注册服务。Linux 校验在临时目录成对渲染同名 service/timer，将 ExecStart 的程序替换为本次可执行的 Rust 测试产物，避免未安装用户命令造成误报。Windows 只解析脚本，不执行注册语句。测试输入在默认 CI 路径内。核对指南与模板一致，若测试直接读取 Markdown，在同一变更中将对应输入加入 ci.yml 的 push/PR 路径例外。定向执行 `cargo test --locked --test cron_templates -- -q`。
- [x] **预登记预算** 为本项目拟定空闲 tick 墙钟 p95 ≤ 1 秒，独立于上游性能数据。新增 `tests/cron_idle.rs` 的 ignored 性能用例，执行 `cargo test --release --locked --test cron_idle -- --ignored --nocapture`。使用本机 release 二进制、无凭据与网络、固定目录布局，每组 30 个全新进程，各测全新空根、已有空任务表和一条未来任务，样本准备不计时。从 spawn 前至 wait 结束计时，不清系统页缓存。逐次验证退出 0、无任务输出和无执行记录，排序取第 15/16 个均值与第 29 个，记录实现版本、平台架构、硬件、负载、原始样本、p50/p95。任一组超标保留原始证据、定位再复测，不事后放宽预算。
- [ ] 真实调度器单列手工表，每平台在获准的隔离用户或测试机以唯一任务名、临时数据根和可控任务注册，核对手动触发、实际等待分钟周期、日志、运行记录、无重入、禁用与清理。可使用缺凭据的安全失败任务验证真实触发与计次，成功执行另由回环集成覆盖。不得改用户已有任务。记录 OS、版本、时间、证据、结果和清理状态，缺实机标待验并阻止 M4 完整签收。

| 平台 | 注册与查询 | 手动及周期触发、日志、运行记录 | 停用与清理 |
| --- | --- | --- | --- |
| macOS / launchd | 待验 | 待验 | 待验 |
| Linux / systemd 用户服务 | 待验 | 待验 | 待验 |
| Windows / Task Scheduler | 待验 | 待验 | 待验 |

- [x] 实施 PR 同步 D15、Schema 的唤醒注册状态、M3 §3.3、M4 §3、迁移表 §3.3、阶段汇总及延后清单。对照 Plan 1–5 已签收证据，汇总四工具、CLI/TUI、恢复、信任、无盘与调度的测试位置、平台及剩余归属。只在实际完成后更新签收状态，保留 M3 独立 TODO 和 M5 接口移交。

## 3. 行为覆盖记录

下表作为实施时的验收清单。新增用例按列出的 target 和场景落位。结果列填写实际 Rust 用例、输入版本、平台、结果和失败修复证据。I1–I4 另按 T1 记录实际调用链，逐行确认后才可结束 T7。

| ID | 锁定上游设计、源码或同包测试 | 任务与 Rust 验收场景 | 结果 |
| --- | --- | --- | --- |
| I1 | `routines/{goal_job,autopilot_job,env}_test.go`、`cmd/seek/main.go` 位置入口 | T1/T3/T7 · routines_subprocess、cron_process 三种 argv、cwd、环境、防递归及真实分发 | 通过。`default_subprocess_spec` → `run_process_with_host` → Flags/Request。routines_subprocess 2 项和 cron_process 的 ordinary_jobs、goal_reports、autopilot_reports 核实实际单参数、覆盖环境、cwd 及禁止递归。 |
| I2 | `cmd/seek/main.go` 的 runGoal、runAutopilot 和 tick 装配，`docs/prd/archive/feature-mobile-push.md` | T1/T2/T5/T7 · cli_unattended、cron_process 报告与终态独立筛选、订阅数量、交付失败 | 通过。`Request::run` → Host.notifier 和 `tick` → WebhookDispatcher 分别接入 PushService。cli_unattended 11 项与 cron_process 验证通配、工作及调度订阅、未命中、失败与重试。 |
| I3 | `goal/{goal,judge,agentworker}_test.go`、`autopilot/{autopilot,decompose,fleet,report}_test.go`、`routines/{run,tick}_test.go` | T1/T3/T7 · goal、autopilot、autopilot_fleet、cron_process 对照停止原因、局部和全失败、无报告、超时、回收与计次 | 通过。驱动报告由位置入口打印，`run_job_locked` 按子进程退出和终止原因结算。agent 的 goal 8、autopilot 7、autopilot_fleet 7 项通过。cron_process 核实无报告、全失败、零任务、超时和 Unix 信号。 |
| I4 | `docs/prd/feature-orchestration.md`、`docs/prd/archive/feature-{goal,autopilot}.md`、`autopilot/{guard,guard_lane}_test.go`、`cmd/seek/tools_flag_test.go` | T1/T4/T7 · cli_tools_whitelist、cli_subagent、cli_unattended、session_runtime 及真实 Fleet 验证交集、守卫、工作树与权限 | 通过。`SessionBuilder` → 动态槽 → `assemble_child` 取父表与模板交集，Fleet 经 AUTOPILOT_EXCLUDED 拒绝唤醒。dynamic_slots 6、cli_subagent 11、session_runtime 37、subagent 24 项通过，cli_unattended 验证真实工作树子表。 |
| C1 | `routinescli/routinescli_test.go`、`routinescli.go`、CLI 审计 J8/J16 | T3 · cli_cron、cli_contract、cli_scaffold、cli_pathprompt 覆盖解析、帮助、别名、各流与退出码、空集、锁冲突和本次回执 | 通过。cli_contract 9、cli_scaffold 9、cli_pathprompt 8 项。cli_cron 覆盖帮助流、别名、JSON、持锁和自删，routines_tick 覆盖不可用锁。 |
| C2 | `routinescli/configcheck{,_probe}_test.go`、`config/config.go` | T2/T3 · cli_cron 验证无目标、离线、有效与无效混合、模板 probe、飞书替身、失败汇总 | 通过。cli_cron 10 项覆盖离线检查、混合失败、脱敏及模板探测。飞书发送在 tools 内注入回环基址，未访问真实服务。 |
| C3 | `cmd/seek/main_test.go::TestCronAutoTickEnabled`、`routines/{flock,tick}_test.go` | T3/T5/T7 · cli_cron、cli_cron_startup、cli_json_ndjson、routines_flock 验证跳过矩阵、短进程收尾、读锁和取消竞争、扫描后过期快照及结算前同名替换 | 通过。cli_cron_startup、cli_json_ndjson、cron_process 核对启动、失败隔离和收尾。routines_flock 4、routines_tick 8、routines_store 8 项通过。修正取消计数与缺失任务报错顺序，复测旧快照及同名替换。 |
| C4 | `tools/wakeup/wakeup_test.go`、`cmd/seek/main.go` 注册与子表 | T4/T7 · wakeup_tool、dynamic_slots、registry_mcp、cli_session_nosave、cron_process 验证注册、D10/D11/D15、重启一次性执行 | 通过。wakeup_tool 3、registry_mcp 9、cli_tools_whitelist 3 和 cli_session_nosave 13 项。session_runtime 的拒绝用例改用不可用目录。cron_process 的 model_wakeup 验证真实登记、持锁跳过、重启仅执行一次。 |
| C5 | `docs/prd/archive/feature-routines.md`、`routines/{schedule,store,env,trigger,gc,run}_test.go` | T3/T7 · 复用 Plan 5 §3 与 routines_*，cli_cron_integration、cron_process 补 UTC、损坏保护、覆盖顺序、触发隔离、无到期清理 | 通过。routines_env、schedule、store、run、trigger、gc 均通过。cli_cron_integration 2 项验证无凭据和损坏保护，cron_process 的 external_triggers 验证 TTL、隔离、无到期清理及锁保留。 |
| N1 | `routines/notify*.go`、`routines/{notify,speaker}_test.go` | T2 · routines_notify、routines_tick、routines_trigger 验证平台、策略、顺序、失败与语音槽 | 通过。routines_notify 3、routines_tick 8、routines_trigger 3 项。将新建通知替身自检放在计时前，保留 5 秒超时和回收断言。仅验证本机平台分支及替身。 |
| N2 | `routines/webhook_test.go`、`docs/guide-webhooks.md` | T2 · routines_webhook 验证所有格式、筛选、并发、模板、取消、重试、无效配置、认证头隔离和 probe | 通过。routines_webhook 7 项，配置、请求体、并发、隔离、取消与重试使用回环服务。原沙箱拒绝监听后在允许回环的环境中复测。 |
| N3 | `routines/feishu_bot_test.go` | T2 · routines_feishu 验证字段、双层 JSON、业务码、缓存与并发刷新、截断和重试上限 | 通过。routines_feishu 和 tools 库内 feishu_bot 用例核实校验、编码、并发缓存、业务码及重试。真实凭据和真实接收端未使用。 |
| U1 | `tui/view.go`、`tui/statusbar_test.go::TestStatusBar_CronBadge` | T6 · status、inline_loop、cli_tui 验证正数、空、刷新、锁占用与无盘 | 通过。根库 cron_badge、status 10、inline_loop 7、cli_tui 19 项。80 列后端夜间费率标签挤掉低优先级徽章，改用短模型名验证，不改变裁剪优先级。 |
| U2 | `tui/update_agent.go`、`tui/session_notify_test.go`、移动推送 PRD §9 | T6 · contracts、inline_loop、goal、cli_tui 验证阈值、Esc、摘要、错误轮与续轮归属 | 通过。TUI goal 17、contracts 4 项，覆盖阈值、Esc、错误、过期 idle、续轮与慢通知。cli_tui 用实际宿主和本地订阅检查长短两轮只发一次。 |
| A1 | `docs/guide-cron.md`、M4 §4 | T8 · cron_templates、cron_idle，三平台真实服务表、冷进程样本、阶段证据索引 | 本机部分通过。cron_templates 经 plutil，cron_idle 90 样本见实施证据。Linux、Windows 语法校验及三平台真实调度器待验，M4 尚未签收。 |

已确认差异沿用 D01/D05 的 Rust v1 与 UTC、D10 的无盘隔离、D11 的分析态写入限制、M4 §3.4 的防递归与 Windows 桌面空操作。锁占用与自删以 Plan 5 的实际回执消除歧义。旧数据兼容场景按总纲约束 4 排除。真实语音、Web 和 ACP 由 M5 承接。

## 4. 整体验收

- [x] 按 [AGENTS.md](../../../AGENTS.md#验证) 协调同一 target 目录，先做各任务定向测试，失败只展开对应场景。最终实现基线统一执行下列门禁一次。相同输入及环境已有可核验证据时复用，变更后重验受影响项。workspace 覆盖默认单元、集成、四工具、工作树、前后台子代理、恢复、TUI、日志与锁回归。额外 feature、release、ignored、原生平台和手工证据独立登记。

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
cargo test --locked --all-features --test dependency_graph -- -q
```

- [ ] 汇总 §3、T8 预算和手工表，静态核查归档链接、冻结资产、依赖、旧目录隔离和活动命令。按 [code-review.md](../../workflows/code-review.md) 评审实现。授权提交后按 [CI](../../../.github/workflows/ci.yml) 验证实现 SHA 的 Linux、macOS、Windows 原生任务、cargo-deny、原生升级回环及 Linux musl 静态产物。M4 收口额外执行 `gh workflow run ci.yml --repo bluetoblack9/JueHArbitrate --ref <实现分支> -f no_cache=true`，核对实际 SHA 和各 job 结论。交叉检查不得代替原生证据。
- [ ] 三平台通过后按仓库流程更新迁移表和 `docs/archive/m4-plan6-scheduler-integration/README.md`，链接计划原件、§3、平台证据和实现 SHA。归档纯文档推送与含实现的 PR 分开判断 CI。目标 main，PR 检查和评审通过后按授权使用 merge commit 保留实现 SHA。确认远端合并、同步 main、验证历史包含和分支清理后才报告合并完成。计划评审阶段不执行以上步骤。

## Review Status

- **状态**　已通过（已冻结）
- **计划基线**　正文 SHA-256 `309c03a38586ca6a96424e3f9430fad3a6904f2c20bb2f229b64907fb64d216f`。取本标题之前正文，以 UTF-8、LF、结尾一个换行计算。核对时将勾选恢复为空、§3 结果列恢复为“待执行”、T8 手工表结果恢复为“待验”，排除追加的实施证据。实质变更按流程重核。
- **本次阶段**　2026-12-28 按 [plan-review.md](../../workflows/plan-review.md) 独立全量评审，用户明确授权复审通过后实施。
- **常规预算**　完整评审 2/3，首次增量评审 0/2。
- **后续阶段及本次实际轮次**　首次完整评审后另行授权的独立全量评审 2/3。首轮核查 8 项任务和 15 组覆盖，第二轮复核契约与修正，确认单任务锁、可取消查询和原子写回可共用既有 Job 等值比较，无需变更存储格式。
- **评审基线**　§1 所列总纲、决策、M4 §2–4、M3 §3.3、CLI、Schema 与依赖约束，用户要求的 Plan 4/5 并行合入后双向核查。Rust `c79b470`，本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`，源码与测试锚点见 §3。
- **功能覆盖**　§3 共 15 组。I1–I4 对应双向接口和五条路径，C1–C5 对应 CLI、调度和工具，N1–N3 对应各通知后端，U1–U2 对应 TUI，A1 对应模板、预算与收口。差异、M3 与 M5 归属见 §1、§3。
- **完整评审覆盖及复核**　已完成。核对任务顺序、调用和依赖、异常与恢复、无盘和旧数据隔离、无 Go 交付、定向目标、三平台验证及 CI 过滤。结论只覆盖计划，所有实施结果待执行。
- **已解决 P0/P1**　无 P0。以下 P1 已在计划中关闭。
  - `M4P6-P1-01`　T3、T5、C1/C3。tick.rs 将锁异常与占锁合并，mark_run_blocking 丢失写回结果。补齐手动回执、错误分流和自删依据，复核正常及提前返回分支。
  - `M4P6-P1-02`　T3、T5、C3。预分发绕过 headless 信号监听，Store 共享读锁可阻塞取消。补齐显式和自动入口取消、持锁回归与已启动任务结算，复核信号和锁的释放路径。
  - `M4P6-P1-03`　T4、T7、I4/C4。assemble_child 的空动态槽不能证明能力正确传递。补齐父表与模板交集、专用 Fleet 隔离及反向拒绝场景，复核 general-purpose 到 runner 的路径。
  - `M4P6-P1-04`　T6、U2。异步 idle 回执与 deferred 提前返回可能造成漏发或串轮。补会话与轮次校验及消费时序，复核 Started、StreamEnded、Idle 和 IdleSynced。
  - `M4P6-IND-P1-01`　独立复审 T3、T5、C3。tick 和 run_one 在单任务锁前读表，原 mark_run 仅按名称回写。增加锁内复核和写锁下快照比对，覆盖一次性任务重复执行与同名任务错记。
- **未解决 P0/P1**　无。
- **延后 P2**　无。
- **最终开工结论**　具备开工条件。本次已获用户实施授权。

## 实施证据

### 本地验证范围

§3 的本地结果均来自 2026-12-28 至 29 日的 macOS 26.6 arm64、Rust 1.90.0，输入为 §1 基线上的 Plan 6 工作区及合成数据。HTTP 只使用回环替身。T8 模板勾选表示文件和本机测试已完成，其他原生 runner 和真实服务以单列记录为准。

- 工作区格式、Clippy、额外的 all-features 依赖图 9 项通过，Cargo.lock 和三个冻结资产无变化。工作区测试使用 `--no-fail-fast` 收集所有目标的结果。首次有 5 个目标失败，保留原始失败结论，修正后按受影响目标复测。
- `session_runtime`、`cli_tui` 和 `cli_worktree` 分别复测 37、19、7 项通过。前两项见 C4/U1，工作树用例在 GC 时限开始前检查生成的 Git 替身。新增的 `cron_process` 关停场景在后台子进程进入回环请求后才允许前台完成，验证取消终态、一次性删除、无重复推送及两把锁释放。另验直接 autopilot 跳过扫描和 goal 启动失败隔离。
- 本机多次出现新生成的可执行文件启动缓慢。实测一次 Cargo 调用改变 mcp-mock 文件编号，同一文件首次空脚本启动 130.22 秒，再次 0.011 秒。直接执行同一构建产物的 7 项 MCP 测试通过。macOS 测试准备阶段单独检查新替身能否在 EOF 后退出，原 RPC 时限及回收断言保持不变。
- 最后以 `cargo test --locked --no-fail-fast --test cli_session_nosave --test mcp_client_stdio -- -q` 复测，两组分别通过 13 和 7 项。工作区首次运行退出 101，所报 5 个失败目标均已按上述范围复测通过。后续改动仅涉及测试和文档，复用未受影响的工作区结果，未再执行整套工作区测试。未执行原生跨平台 CI、真实服务注册或正式代码评审。

### 双向核查与阶段归属

基线和本地参考版本见 §1。合并差异复核以 `d99b86b..c79b470` 的根 CLI、agent 和 TUI，以及 `199127d..c79b470` 的 routines 和唤醒工具为范围。两组均无内容差异。I1–I4 的调用链见 §3。两个计划通过进程参数和退出码交接，根宿主分别适配工作报告和调度终态，tools 未新增对 agent 的依赖。

| 范围 | 证据及责任 |
| --- | --- |
| Plan 1–3 | [迁移表 §3.3](../../MIGRATION.md#33-m4) 各计划原件、覆盖表与归档记录工作树进入和退出、前后台子代理、权限、审计和续作。回归入口为 worktree_tools、subagent、session_runtime 和 cli_subagent。 |
| Plan 4–5 | 目标循环和并行工作树的驱动、守卫及工作报告见 goal、autopilot 和 autopilot_fleet。调度、触发、记录、回收和第四个工具 schedule_wakeup 见 routines_* 与 wakeup_tool。 |
| Plan 6 | CLI、TUI、无盘和联调覆盖见 §3。原生三平台 CI 与 T8 真实调度器证据单列。M3 手工项及 M5 移交见[延后清单](../../deferred.md#m4-收口核对)。 |

### 空闲 tick 样本

2026-12-28 20:20 CST，macOS 26.6 (25G72)，Apple M4 Pro，arm64，可用并行度 12。启动前 1/5/15 分钟平均负载 4.52 / 3.99 / 3.55，同机有调试测试。版本 0.1.0，工作区 `c79b470+plan6`，release 二进制 SHA-256 `38193273e61d7f66408bfd4ab29024f732bebcabbca19b046d9c93994416595d`。按 T8 运行 `cron_idle`，90 个新进程均静默退出 0，均无运行记录。各组保留全部样本，按第 29 个顺序统计量判定。

| 数据根 | p50（ms） | p95（ms） | 判定 |
| --- | ---: | ---: | --- |
| 全新 | 3.455479 | 5.228542 | 通过 |
| 空表 | 3.050771 | 3.398417 | 通过 |
| 未来任务 | 3.501875 | 4.122417 | 通过 |

首次运行耗时 105.406312125 秒，明显超过一分钟调度周期。该点计入分布，首启延迟的原因尚未确认。p95 通过仅适用于上述机器、负载和采样方式。

原始墙钟时长按执行顺序列出，单位均为毫秒。

```text
fresh-root 105406.312125 5.105084 4.825667 5.228542 4.810042 4.937958 4.381958 4.456417 3.820916 3.837375 3.527375 3.398458 3.5125 3.264333 2.867792 3.163625 3.582791 3.246 2.927458 3.51875 3.212541 3.306792 3.187375 3.196083 2.966042 3.355584 3.609792 3.3925 3.082916 2.972791
empty-table 3.054333 3.138 3.025917 3.410208 3.192125 3.036125 3.057375 3.214458 2.968208 2.948916 3.256916 3.155708 2.877375 2.908916 3.060917 2.894083 3.045625 2.901792 2.940209 3.047209 2.921 3.27625 2.871 3.08225 2.887958 3.085375 3.398417 3.20325 2.923958 3.139375
future-job 3.927917 3.683417 3.241083 3.467375 3.064333 3.146458 2.990958 2.963 3.204459 3.286459 3.276125 3.737834 3.449875 3.958958 3.73325 2.924167 2.929666 3.364417 3.559708 3.928959 3.537583 3.962917 4.122417 3.905625 3.19975 3.408542 4.387 3.691583 3.885083 3.536375
```
