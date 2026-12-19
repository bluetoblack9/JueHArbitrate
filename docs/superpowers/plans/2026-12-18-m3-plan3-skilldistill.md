# M3 Plan 3｜技能提炼、自动草案与相似度差异

**目标**　交付 [M3.2 批 B](../../plans/m3-tui.md) 的 B1–B3。手动和自动路径共享从会话筛选到查重的 L0–L2。自动路径另经模型复核 L3 和草案合并 L4。用户通过 `arbitrate skill drafts show <name>` 查看最相近的已安装技能与正文差异。自动流程不能安装技能。

## 0. 开工基线与分工

- 以 `main @ cefdbe5c97d8650f9717ca361c806a86e8c21d93` 为基线。M3.0 会话底座可用，Plan 2 已合入 PR #22。遵守 [AGENTS.md](../../../AGENTS.md)、[总纲](../../seek-rust-rewrite-plan.md) §重写与评审边界及约束 1–5、7–11、13、[决策](../../DECISIONS.md) D01/D05/D08/D10、[阶段契约](../../plans/m3-tui.md) §1、M3.2、§3.2–3.3、§4–5 和 [M2 Schema](../../m2-state-schema.md) §1–2、§5、§9。
- 按 [迁移映射](../../MIGRATION.md#32-m3) 与 [上游锁定记录](../../../UPSTREAM-REFERENCE.txt) 读取本机 `UPSTREAM-REFERENCE.local.txt` 指定仓库，缺省用项目记录的路径。必须能只读访问提交 `cb27b90d2979f5f840526100b28ade586d034df9`，缺仓库或提交时停止并请开发者补齐。下文上游路径均相对该提交。对照 `docs/prd/feature-skill-distill.md` 的实施状态、§4、§6–8 和源码、同包测试。保留已交付行为，无独立草案收件箱模态、转换器或新增安装入口。
- 只使用 Rust 2024、固定工具链、现有依赖和自有数据。禁止引入 Go 源码、构建、程序、测试、黄金输出或旧格式兼容。仅使用 `Paths` 指向的 Rust 目录、显式环境变量和公开技能包格式，不探测旧目录。保留 `SEEK_*` 与协议字段，命令、提示及诊断用 `arbitrate`。不改冻结资产、现有 fixture、模型车道、工具注册或会话前缀。
- 新增文件除另注外相对 `crates/arbitrate-agent/src/skilldistill/`。在 `crates/arbitrate-agent/src/lib.rs` 导出模块；周期文件读写在 state，调度和模型调用在 agent，终端输出在根 CLI。对照 [依赖图门禁](../../../tests/dependency_graph.rs)，不新增 crate、feature、脚本或网络依赖。state 仅依赖 core 及既有第三方库，不引入 Tokio、provider 或 UI。
- 执行顺序为 Task 1 → 2 → 3，Task 4 可独立完成，Task 5 汇合 1–4，Task 6 接入会话。Task 7 只依赖 Task 2，最后执行 Task 8。每项先写可失败的 Rust 行为用例，再实现并核对失败原因和修复结果。保持计划正文稳定，实际覆盖和结果追加在评审记录之后。

## 1. B1 提炼核心

### Task 1　会话门控、输入和证据

**文件**　新增 `mod.rs`、`funnel.rs`、`crates/arbitrate-agent/tests/skilldistill.rs`。对照 `internal/skilldistill/skilldistill.go:47–391` 和 [消息类型](../../../crates/arbitrate-core/src/types.rs)。

- [ ] 导出 `SkillCandidate { name, description, body, evidence, l2_note, l2_grey_names }`、`Rejection { name, reason, stage }`、`GateResult { pass, boost, detail }` 与纯函数。字符串字段拥有数据，证据与灰区名为字符串列表，模型不得提供内部 L2 判定。记忆上下文只取 `ProjectMemory::index()` 返回的名称和 tagline，缺失时传空切片。
- [ ] `mechanical_gate(&[Message])` 跳过 system，其余每条计一次，累加 `tool_calls.len()`。满 20 条且至少 3 次调用才通过。非 system 正文含区分大小写的 `Pitfall:` 时设置 boost，只影响批处理顺序。保留成功、门槛不足及优先信号的计数文案，未通过零 API。
- [ ] 提取请求和 `render_transcript` 共用逐行渲染，跳过 system。普通行按 `role: content` 输出，再逐个输出前置两空格的 `[tool call: name(arguments)]`。tool 行只输出 `[tool result id]: content`，id 用 `tool_call_id`。逐行 LF，参数上限 200 字节、结果 800 字节，超出取预算内最长完整 UTF-8 前缀再加 `…`。不拼接 reasoning、预测、附件数据或系统上下文，不改输入历史。请求保留上述渲染的所有行，验引文时遵循 `RenderTranscript` 的截取规则，只在独立渲染的会话行中取首个 `=== end conversation ===` 之前的文本，不从包含技能清单和记忆的完整请求切片。
- [ ] `parse_skill_candidates` 先去首尾空白，剥开头三反引号围栏的首行和末围栏，跳至第一个 `[` 或 `{`，单对象等价于单元素数组。空数组正常。空响应、找不到起点、畸形 JSON、尾随非空垃圾和字段类型不符为整次提取错误。忽略无关字段，缺失或 null 的字符串/证据按空值处理，数组中的 null 候选按缺名拒绝。按上游顺序逐条拒绝缺名（显示 `(unnamed)`）、名称非法、描述或正文全空白，stage 为 `shape`，不丢合法同批项。复用 `arbitrate_state::skill::is_valid_skill_name` 的 `[a-z][a-z0-9-]*`，不套用记忆候选的长度与分段限制。
- [ ] `verify_evidence` 遍历引文，trim 后忽略空串，在提取请求中的会话段逐字、区分大小写查找，返回缺失项。任一缺失拒绝整条，stage 为 `evidence`，原因含缺失数与总数。保留原始证据用于草案。最多 3 候选、名称 ≤40 字符、1–3 条证据和指定标题是提示要求，解析器不额外截断列表或拒绝无引文候选。

**验收 F1**　门控表含 19/3、20/2、20/3、纯问答、system 中的调用与优先信号、tool 计数。用独立预期串核对多调用、Unicode 截断边界及字面工具结果。覆盖围栏、前导说明、混合合法/非法条目、空白证据、仅在清单、记忆、截断外或正文中结束标记之后出现的引文、多引文中一个伪造和完全匹配。清单或 M tagline 含结束标记时，真实会话中的引文仍通过。区分整次失败与逐条拒绝。

### Task 2　查重与最近技能

**文件**　`funnel.rs` 与模块导出、`tests/skilldistill.rs`（agent）。对照 `skilldistill.go:398–581`、[SkillSet](../../../crates/arbitrate-state/src/skill.rs)。

- [ ] 按字符取 Unicode 简单小写（`İ` 对应 `i`，`Σ` 始终对应 `σ`），按 Unicode 空白拆词并以单空格连接，按字符取连续三元组去重。交集数除以并集数得到 `f64`，任一集合为空返回 0。不按字节分片，不做分词相似度或按出现次数加权。
- [ ] `check_novelty` 先以 `SkillSet::get` 拒绝已安装同名，提示 `arbitrate skill update` 或编辑。候选比较文本为 `description + "\n" + body`，先逐个对比 `SkillSet::list()` 的 **description**，再对比每项记忆的 `name + " " + tagline`。仅严格更高才替换最佳项。同分保留最先遇到的项，技能优先于同分记忆。
- [ ] 用未舍入值分档。最佳分 ≥0.60 拒绝（`L2`，原因区分记忆和技能），≥0.35 且 <0.60 保留并标 GREY，否则 PASS。GREY 在候选上保存包含最佳名称与两位小数得分的 note，以及所有灰区命中名称排序去重后的列表。PASS 不带灰区信息。此层不对同批候选互相去重。
- [ ] 导出 `nearest_skill(desc: &str, body: &str, skills: &SkillSet) -> Option<(String, f64)>`，复用同一评分和严格更高规则，仅看已安装技能，包含内置项。无同名短路、无记忆、无灰区截断。空集或最高 0 返回 `None`。

**验收 F2**　`İab` 与 `iab`、`AΟΣ` 与 `aοσ` 均得 1。另测英文大小写、中文、混合空白、重复三元组、少于三字符、同名拒绝、描述与正文分工、并列、记忆优胜和灰区排序。可用 `abcde` 和 `fghijklmnopqrstu` 组成规范化后 22 字符的候选，对比前 9 和 14 字符，交并比分别为 7/20 和 12/20。再测上下邻值，确保与 CLI 的显示舍入分离。

### Task 3　模型请求、L3 与草案渲染

**文件**　新增 `distiller.rs`，补 `mod.rs` 和 agent 的 `tests/skilldistill.rs`。对照 `skilldistill.go:163–261,586–842`、[现有 ChatClient](../../../crates/arbitrate-agent/src/distill.rs) 和 [请求替身](../../../crates/arbitrate-agent/tests/distill.rs)。

- [ ] `Distiller::new(Arc<dyn distill::ChatClient>)` 默认 `MODEL_V41_FLASH`。提供模型和候选数设置，空模型与非正上限分别回到默认模型与 3。复用非流式 `ChatRequest`，依 `should_enable_thinking` 开启 thinking。只发 system、user 两条新消息，取第一 choice。取消优先，调用前后复查，等待中可取消。客户端失败、无 choice、解析错误均显式返回，不伪装为空候选。
- [ ] 异步 `extract` 接收历史、技能集合、记忆索引和 `CancelSignal`，返回保留与拒绝两个有序列表。门控由调用方执行。按上游常量保留英文提示、分段、空项 `(none)`、JSON 要求及拒绝条件，仅作产品名适配。依次带上候选上限、技能 manifest、记忆 `- name: tagline`、会话段与空数组提示。要求真实可复用流程、具体触发场景、步骤、验证、可选引用和逐字证据，排除项目决策、偏好及通识。先收集全部 shape，再按有效候选顺序执行证据核对、L2；拒绝项含原因，PASS/GREY 保序返回。
- [ ] 异步 `filter` 对自动路径的 **每一个** PASS/GREY 候选分别发一次独立请求。按 `SkillFilterPrompt` 及其拼装顺序带技能 manifest、M 索引、按灰区名从技能集查到的正文（按 Task 1 截断规则各限 1500 字节，逐段分隔）、候选名称/描述/正文。缺失项跳过，不发送原会话。允许 JSON 或普通/小写 json 围栏对象，仅接受大写 `ACCEPT`、`REJECT`，可带 reason。未知、散文、无 choice 或坏 JSON 为错误。手动与预览调用不走 L3。
- [ ] `render_skill_md` 按上游生成 YAML frontmatter，顺序为 name、`description: |`（先去尾 LF，非空行缩进两空格，保留内部空行）、`version: 0.1.0-draft`、`license: MIT`、`author: distilled`。分隔后空行，正文去尾 LF 再加一个 LF。用 `skill::parse` 回读验证，失败不落盘。导出 `PROMPT_REV = "skill-distill-v1"` 和渲染函数给草案写入方。

**验收 F3**　记录请求并独立断言模型、thinking、角色、段落、截断、空上下文、第一 choice、拒绝顺序及灰区注记；测试无结果、错误、取消及 L3 合法/非法决定。渲染后经正式解析器核对多行描述、版本、作者、许可和正文。手动调用模拟先门控再提取，灰区可审阅，确认零过滤调用、零持久化。

## 2. B2 自动路径与共享会话

### Task 4　项目周期与单批调度

**文件**　新增 `crates/arbitrate-state/src/skill_distill_state.rs` 并从该 crate 的 `src/lib.rs` 导出，存储单测放模块内。在 agent 新增 `auto.rs` 与 `crates/arbitrate-agent/tests/skilldistill_auto.rs`。对照 `internal/skilldistill/auto.go:56–275` 及 M3 §3.2。state 只管版本、路径和读写，周期策略由 agent 持有。

- [ ] `SkillDistillState` 只含必填 `schema_version: u32 = 1`、`last_distill_at: i64`（UTC Unix 秒，0 表示无上次水位）、`sessions_since_distill: u32`。在 `Paths::project_dir(&canonical_cwd)` 下读写 `skill-distill-state.json`。仅文件缺失返回 `(1,0,0)`，读取不建目录。按 Rust 版本及异常规则，缺字段、旧时间字符串、坏 JSON、未知版本或 I/O 错误要携路径返回，原文件不变。保存也检验版本，调用 `fs_atomic::atomic_write_bytes(path, &bytes, true)`，由 `ensure_private_dir` 保护父目录。Unix 新目录 0700、文件 0600，拒绝末级目录链接。禁止借用 `dream-state.json` 或写项目记忆内容。
- [ ] `AutoHook` 实现 `hooks::Observer<SessionStartEvent>`。每次启动读 `SEEK_AUTO_SKILL_DISTILL`，trim 后忽略大小写，仅 `1/true/yes/on` 启用。缺省关闭。生产只在有持久化、真实 DeepSeek 客户端、技能集和有效项目/会话存储时装配；技能集为空仍可用。无盘、未启用、启动已取消均在任何周期 I/O 和派发之前返回。与 M2 记忆提炼开关、`auto_distill` 选项互不控制。
- [ ] 同一个 hook 串行化周期的读、加一、判定、写回和任务登记，每次符合条件的启动都计数，含恢复。用一次取时同时计算到期与本批水位。次数饱和累加，达到 8，或上次水位非零且 `now.saturating_sub(prev) >= 604800` 即到期。未来水位不触发时间条件，次数仍有效。未到期或已有批次运行时只保存新计数，不改上次水位、不排第二批。
- [ ] 到期且空闲时捕获旧值 prev，先原子发布 `last_distill_at=now, sessions_since_distill=0`，再启动后台任务。发布失败不启动；读写失败经会话现有诊断通道报告，不污染 stdout 或终止主会话。批次失败、过滤拒绝或取消均不回滚水位。运行中积累的计数留到后续启动判断，结束时不得清零。并发范围与上游同为同一 hook 实例，不持有会话 writer 或草案锁做推理。
- [ ] 为调度提供可注入时钟、开关读取和批次执行函数。函数接收前后水位及取消信号，返回可派发的 future。Task 4 先用屏障替身，Task 5 接入真实批处理并用假 ChatClient 复验。短周期文件事务放在阻塞线程。可用异步互斥量保护当前 `JoinHandle` 的检查与登记，利用完成状态允许下一批，避免手工 running 标志在异常后残留。仅在调度期间串行，网络、会话扫描、草案整理均不占该锁。普通同步锁不跨 await。

**验收 A1**　目录不存在、写入重启、权限、未知版本及坏文件保留、保存失败无临时残留。验证空值/假值/真值、7→8、初次无水位、差 1 秒与恰满 7 天、回拨、达到次数与天数同时满足。令初值 7，让首批停在屏障处，并发发送共 4 次启动，断言一次派发、下轮计数 3。用同步屏障验证进入后台前重置已落盘，批次未完成时通知已返回。保存失败不派发，失败后下一次能重试。

### Task 5　只读窗口、模型过滤、合并与统计

**文件**　`auto.rs`，需要拆分时将批处理放同目录 `batch.rs`；复用 [Store](../../../crates/arbitrate-state/src/session/store.rs)、[DraftStore](../../../crates/arbitrate-state/src/skillmgr/draft.rs)、[StatsWriter](../../../crates/arbitrate-state/src/skillstats.rs)。参考 `auto.go:278–555` 和 `internal/skillmgr/draft_test.go`。

- [ ] 提供只读 `SessionReader` 端口与 Rust Store 适配器，测试可注入列表和加载故障。用 `Store::list_project(project_id)` 的根会话升序结果，按更新时间、ID 逆序选择最新至多 50 条。上游以高精度时间取 `(prev, watermark]`。Rust 按 M2 Schema §1 只存 Unix 秒，本批仅封存已结束的秒，使用 `prev <= updated_at < watermark`，prev 为 0 时无下界。保持文件中的水位为实际触发秒，7 天判定不减秒。扫描后在同秒发布的历史留给下批，不重叠、不跳秒。列表已排除空 cwd、其他项目、分支和压缩子会话。**先截断再加载**，失败或落选不递补。用 `Store::load(id)` 的 `LoadOutcome.session.messages` 读取已提交历史，严格读取失败跳过该会话，不做恢复、截尾或保存。加载时再次排除已改变的项目、父子身份和已不在窗口内的历史。
- [ ] 对窗口完成 L0 并记账。通过的会话按 boost 稳定置前，两组各自保持由新到旧。按队列顺序每个会话提取一次，先记录拒绝再处理保留项，候选按响应顺序逐个过滤与合并。整批 10 分钟，每次提取 90 秒、过滤 60 秒，内层不得晚于批截止时间。局部超时/提取出错跳过该会话，过滤超时/错误/拒绝只丢当前候选。批截止或宿主取消时丢弃待决模型 future，已发起且中断的调用按所在层记一次 ERROR，未发起的调用不记账。停止后续扫描、请求与合并，等待已开始的持久化操作收尾后执行 GC。
- [ ] 仅 L3 ACCEPT 进入 L4。遍历 `list_all_drafts()`（含 weak），按现有返回顺序逐行取首个同名或 **描述对描述** Jaccard ≥0.60 的草案。无跨行同名优先或最高分重排。命中用匹配名调用 `strengthen_draft`。新建只用 `render_skill_md` 和 `write_draft`，遇 `SkillMgrError::AlreadyExists` 的同名竞争再尝试一次同名强化。其他错误保持原件并跳过，不通过错误字符串猜测。
- [ ] 来源为实际根会话 ID、路径派生的项目 ID、当前 UTC 秒。trace 第一项为 `L3/ACCEPT`，仅有 note 时再跟 `L2/GREY` 并填写 note，保留候选证据。新建 v1 sidecar，weak、recurrence 1、建议 project，generator 包含本次模型及 `skill-distill-v1`。复用 DraftStore 的时间、锁、同 session ID 幂等、第二个独立来源变 reviewable、两个不同项目建议 user 等规则。强化只改 sidecar。不得直接写包目录、安装、批准或调用可安装工具，草案不进入技能清单。
- [ ] 每个已启动的批次统一收尾一次 `gc_drafts(now, 0, 0)`，含列表失败、空窗口、全淘汰、超时及取消。复用默认 14 天（按更新时间、缺失时按创建时间，严格超过）及上限 10 的存储策略。同步 I/O 交给阻塞线程，写入与 GC 顺序可观察。GC 或统计失败不改变主会话结果。

**遥测 A3**　复用现有本地 `.stats.jsonl`，每事件一次 `StatsWriter::append`，用 v1、Unix 秒、`provider=distill-auto`、批次模型、项目 ID、来源会话 ID、stage、verdict。写入失败不阻断漏斗，无 writer 则跳过。按 [Schema §5.2](../../m2-state-schema.md#52-statsjsonl) 和 `skillstats.rs::validate`，缺少候选的 L0/L1 以非空 `(session)` 表示，这是无法与合法技能名冲突的会话级标记。其余用实际候选名或 shape 的 `(unnamed)`。保留既有空技能名坏行规则，不记录原始会话、引文、凭据或模型响应。

| 情况 | stage / verdict |
| --- | --- |
| 每条成功加载的历史 | L0 / PASS 或 DROP |
| 整次提取出错 | L1 / ERROR |
| 单候选拒绝 | shape、evidence 或 L2 / REJECT |
| 自动模型复核 | L3 / ACCEPT、REJECT 或 ERROR |
| 成功创建或强化 | L4 / DRAFT 或 STRENGTHEN，重复来源幂等返回仍记 STRENGTHEN，合并失败不记成功 |

**验收 A2–A4**　用固定时钟、假 ChatClient、真实临时 Store 与 DraftStore，复验 A1 并分开核对以下场景。

1. **A2 窗口与超时**。列表失败、上下界和同秒 ID 排序、超过 50、旧会话再次更新、扫描后同秒提交的历史本批不读取且下批只读取一次、读错、派生会话及跨项目、Pitfall 优先与同组稳定。无候选零 L3；PASS 和 GREY 均实际过滤。用可控 Tokio 时间和屏障测三种超时，验证短路、下一项与批末 GC。
2. **A3 漏斗计数**。两条会话分别在 L0 淘汰和进入提取。后者同一次返回四项，依次制造形状、伪造证据、已装同名及一个通过。断言 L0 两行、三种 REJECT 各一行、L3 ACCEPT 和 L4 DRAFT 各一行，其余为零。另测提取失败、过滤失败及拒绝、草案失败与统计失败。agent 测试用 `read_stats` 与 `aggregate_funnel` 对照真实记录，另查 `aggregate_calls` 和 `idle_skills` 不受影响。产品命令的文本与 JSON 聚合在根包 E2 验收。
3. **A4 草案与回收**。真实写入后重启，weak 可由 `list_all_drafts` 读到，默认列表和加载器不可见；批内合并、跨批独立复现、同会话重入、跨项目强化、首个相似命中先于后续同名、同名创建冲突、坏 sidecar 不覆盖。核对证据、trace、generator、状态、原 Markdown 字节、来源数及安装目录不变。单测 GC 年龄等号、超龄和超容量。

### Task 6　共享入口和会话退出

**文件**　修改 [session.rs](../../../crates/arbitrate-agent/src/session.rs)，复用 [hooks/registry.rs](../../../crates/arbitrate-agent/src/hooks/registry.rs)，核对 [headless.rs](../../../src/cli/headless.rs) 的 `attach_context`、`attach_writers`、`execute`，仅在注入所需时调整。测试放 `crates/arbitrate-agent/tests/session_runtime.rs` 和根 `tests/cli_skilldistill.rs`（新增）。

- [ ] 在 `SessionBuilder::start_detailed` 里，`Agent::new` 消费配置、首次 `notify_session_start` 前，经 `cfg.hooks.register_session_start` 注册一次，沿用既有 observer 顺序和返回的 `HookFuture<'_, ()>`。不增加 CLI 第二次通知，不移动首次会话文件发布时点。使用 `Lane::DeepSeek` 的客户端、save 与 `store_ref`。普通 provider、`Storage::Memory` 和无盘路径不注册，不启动模型、不派发 GC。
- [ ] 在 `session.rs:407–425` 的 shell 注册后、`self.skill_stats.map(...)` 及 `client.map(...)` 之前注册。克隆 `client`、可选 writer 的 Arc、`store_ref`、`skills_slot` 与 `memory_project`，保留现有工具依赖。observer 无错误返回值，周期读写错误携路径送入现有 `warnings` 队列，随 `shutdown` 返回给宿主。以 `project_id(&self.cwd)`、`self.paths.project_dir(&self.cwd)` 绑定会话项目和周期，避免误用可能经项目标记覆盖的记忆 ID。以 `paths.user_skills()` 构造 DraftStore；`ProjectMemory` 可缺省，只有手动路径依赖它。自动实例采用装配时非空 `SEEK_SKILL_DISTILL_MODEL`，不改变主模型或手动默认值。每批启动时取 `SkillSetSlot` 中的 Arc 和 M 索引快照，释放锁后工作。`reset_for_new` 复用同一注册项，在技能更新后的通知获取新快照。分支和压缩不额外发启动通知。
- [ ] 由 `SessionRuntime` 持有可取消的批次管理对象，任务只持依赖快照，避免 Arc 环。首次通知有外部信号时以 `CancelSignal::child` 产生批次信号，无外部信号时用 `CancelSource::new`。管理对象保存本批的 source 与句柄，关闭时取消并取出句柄，释放锁后等待。`/new` 的 `SessionEnd` 不代表宿主退出，后续 `notify_session_start(..., None)` 仍能取消和回收。正常关闭、启动取消和创建 writer 失败均走 `shutdown`，在收集告警前停止并等待批次退出和清理，保持原会话保存与结束通知顺序。短 headless 命令退出不等待模型自然完成，不让后台继续写盘，不为未完成批次回退已发布水位。不增加 `SessionEnd` 模型请求，不把提炼历史、费用或错误混入前台对话。

**验收 A5**　按 `tests/support/http.rs::deep`（agent）构造指向回环服务的 `Lane::DeepSeek`，用屏障控制模型答复。涉及开关的用例在隔离测试子进程中设置环境，复用 `session_runtime` 的测试入口，禁止修改并行测试进程的全局环境。覆盖创建/恢复、热重载后再启动、缺项目记忆、非 DeepSeek、启用记忆提炼但关闭技能提炼及反向组合。验证首次通知前已注册、无双计、未知版本仅报一次路径告警且不覆写、模型挂起不阻塞前台、短命令收尾及取消后无迟到写入。真实 headless 三入口和无盘验收见 Task 8。

## 3. B3 命令与联合验收

### Task 7　草案详情与相似度差异

**文件**　修改 [skill.rs](../../../src/cli/subcommands/skill.rs) 的 `DRAFT_SHOW`、子命令说明和 `draft_show`，补 [tests/cli_skill.rs](../../../tests/cli_skill.rs) 和 [缓冲入口测试](../../../tests/cli_subcommands_buffered.rs)。对照 [CLI 审计](../../cli-source-audit.md)、`internal/skillcli/drafts.go:161–228` 与 `drafts_test.go`。

- [ ] 保留预分发、只接受一个名称、用法和错误流，不创建 provider、会话或调用模型。沿用现有来源、状态、复现次数、建议作用域、日期、漏斗与整份 SKILL.md 输出。在原来的 `skill::parse` 处保留解析值。坏稿已打印内容仍可见，随后按原上下文返回错误，不追加最近项。
- [ ] 用 `LoadedSkills::read()?.skills` 获取与当前环境一致的有效集合，覆盖项目、用户和内置技能及既有遮蔽规则。保留逐包加载容错，整体失败加 `drafts show: load installed skills` 上下文。调用 Task 2 的 `nearest_skill`。输出前空行、行末 LF。下表中 `s` 是 [0,1] 的原始分数，展示用两位小数，对齐锁定版实际输出（阶段表所称相似度百分比不乘 100 或追加百分号）。

| 条件 | stdout 追加内容 |
| --- | --- |
| 无正分 | `nearest installed skill: none (no meaningful overlap)` |
| 0 < s < 0.35 | `nearest installed skill: none (best {name} at {s:.2}, below the 0.35 grey-zone threshold)` |
| s ≥ 0.35 | `nearest installed skill: {name} (similarity {s:.2})`，随后一份统一 diff |

- [ ] 旧文本用已装 description，只有 body 非空才追加两个 LF 和 body。新文本始终为草案 description、两个 LF、body。调用 [core::diff::unified](../../../crates/arbitrate-core/src/diff.rs)，文件标签用 `{nearest} vs draft {draft.name}`（`draft` 已接收 `detail.info`）。按上游给返回串再写一个换行，空差异亦保留。确保输出错误向上传递。按项目已有 diff 预算在分配二次方矩阵前检查输入，见 Task 7 验收。

**验收 C1**　对真实二进制和既有缓冲入口断言无命中、低正分、恰到阈值、高相似、同名、并列、内置项和项目遮蔽。用手写小样本断言精确空行、标签、hunk、增删方向，覆盖旧正文为空和相同文本。保留参数错误、坏稿、损坏 sidecar、安装批准与拒绝回归。相同文本沿用 `unified` 直接返回空串。不同文本按 [M2 输入限制](../../deferred.md) 对齐 [edit 预览](../../../crates/arbitrate-tools/src/tools/edit.rs) 既有 1 MiB 单侧和 1,000,000 LCS 单元预算，按 `split_lines` 的 LF 规则计行，末尾 LF 不多算空行，按 `(旧行数+1) × (新行数+1)` 饱和计算，等号允许，超限给出明确 diff 过大错误并保留已打印的草案与得分。验证无网络、无直接安装、读取前后目录与字节不变。

### Task 8　真实宿主、无盘与交付门禁

**文件**　`tests/cli_skilldistill.rs`，按 `tests/m2_headless.rs` 将 `tests/support/host.rs` 引入为顶层 `mod host`，复用 `tests/support/{mod,mock_http}.rs`，现有 `tests/m2_headless.rs` 与 `tests/cli_json_ndjson.rs` 作回归。保持生产网络与持久化配置不变。

- [ ] **E1 真实路由**。以 `tests/support/host.rs` 的隔离子进程、`Host.endpoint` 和合成 DeepSeek 凭据驱动 `headless::run_with`。传 `-no-suggest` 排除预测调用。该入口由 libtest 运行，检查事件前只去除已知测试框架前缀，不能过滤未知非 JSON 行。另由 `cli_json_ndjson` 对真实二进制 stdout 逐行验收。分别验证 `-p`、`-json -p` 与管道输入（写 stdin 后关闭）。先以未到期与已关闭分支证明每种入口真正收到主请求、主答复和计数差异，JSON 输出仍符合 NDJSON 协议，诊断不混入事件流。恢复用 Rust 创建的会话，核实仍计一次。普通兼容 provider 即使启用也零自动请求。
- [ ] **E2 跨层正例**。临时目录中以 Rust Store 创建符合门槛的同项目根历史与一个派生历史，用 `save_atomic_at` 将合成历史提交于已结束的秒，按实际规范路径预置计数 7。在测试替身 `mock_http.rs` 增加按 `Recorded` 返回 `Reply` 的可选回调，原 `MockHttp::start` 的队列行为不变。记录请求并释放锁后再调用回调，按流式标志与提示分别响应前台 SSE、提取 JSON、过滤 JSON，不依赖并发到达顺序。主对话保持可控挂起，观察一次提取、一次过滤、草案和 L4 行后放行。用超时封顶，出错也释放服务。核验真实模型覆盖、来源、重置、`arbitrate skill stats --distill` 文本及 `--json` 聚合、默认草案列表隐藏、显式 show 和 loader 不变。强化场景保留首批草案，改用新的临时 `SEEK_SESSIONS_DIR`，同样用已结束的秒提交第二个独立会话，预置早于其更新时间的水位和计数 7，再触发并验证同一草案变为 reviewable。真实连续窗口的开闭边界由 A2–A4 的可控时钟验证，避免依赖两轮进程跨秒。另让主对话先结束验证关闭路径。
- [ ] **E3 禁写**。开启自动提炼并执行 `--no-save` 真实 DeepSeek headless；分别从三目录不存在、已有周期到期且有历史/草案/统计文件的状态启动。先后对 `SEEK_HOME`、`SEEK_SESSIONS_DIR`、`<canonical_project>/.arbitrate` 调用 `snapshot_tree`，断言不存在仍为 None，既有目录项与字节完全不变（含锁及临时文件）。预置场景包含可被 GC 淘汰的超龄草案。同时断言前台真实成功、零提取和过滤请求、零 GC。默认关闭的持久化对照只禁止技能自动路径的副作用，正常会话保存仍发生。环境仅对子进程设置，不改测试进程全局变量、不接触真实用户数据。另在临时 HOME 的 `.seek` 与项目 `.seek` 放入可识别的诱饵历史和技能，确认不选入窗口、不进入 manifest、目录快照不变。
- [ ] **E4 门禁**。执行下列检查，核对非零目标用例、失败和忽略原因，按实际平台记录。新增用例均用 Rust 入口、合成会话和离线替身，预期由本计划和存储契约推导。不得从现实现或上游运行输出生成期望值。

```sh
cargo test --locked -p arbitrate-agent --test skilldistill --test skilldistill_auto -- -q
cargo test --locked -p arbitrate-agent --test session_runtime --test distill --test memory_hook --test hooks -- -q
cargo test --locked -p arbitrate-state --lib skill_distill_state -- -q
cargo test --locked -p arbitrate-state --test skill_and_mgr -- -q
cargo test --locked -p arbitrate --test cli_skill --test cli_skilldistill --test m2_headless --test cli_json_ndjson --test cli_subcommands_buffered -- -q
cargo test --workspace --locked --test dependency_graph -- -q
cargo test --workspace --all-features --locked --test dependency_graph -- -q
cargo fmt --check --all
cargo check --workspace --locked
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

实施后按 [代码评审流程](../../workflows/code-review.md) 核对本地结果。按 [CI 工作流](../../../.github/workflows/ci.yml) 等待实现 SHA 的 Linux、macOS、Windows 原生检查，含 Windows 构建、Linux 依赖审计、musl 构建与静态链接、版本、升级试运行和 Inline Spike 冒烟。按 AGENTS.md 在同一 PR 更新迁移表和归档，补记 Plan 2 已签收（PR #22，`cefdbe5`）。同一 PR 在 M2 Schema §5.2 补记会话级 `(session)` 约定，并将 M3.2 的相似度展示明确为两位小数比值。M3 总进度及延后清单留里程碑收口。

## 4. 行为覆盖表

| 本地 Seek 设计或测试锚点 | 任务、Rust 用例组与验收 |
| --- | --- |
| `skilldistill_test.go` 的 MechanicalGate、ParseSkillCandidates、VerifyEvidence、Extract 系列 | Task 1、3，F1/F3。门槛、请求、逐条拒绝与错误、证据边界 |
| 同文件 CheckNovelty、TrigramJaccard、NearestSkill、Filter、RenderSKILLMD 系列 | Task 2、3，F2/F3。独立阈值向量、灰区、模型判定、合法包回读 |
| `auto_test.go` 的 AutoEnabled、AutoDue、SessionStartDoesNotBlock、ConcurrentStartsSingleBatch | Task 4、6，A1/A5。状态、先重置、单批并发、退出 |
| 同文件 EndToEnd、InBatchMerge、SecondBatchRecurrence、SameSessionReentryNoRecount、GCAgedDraftsRemoved，`internal/session/listproject_test.go` 与 `internal/skillmgr/draft_test.go` | Task 5，A2–A4、E2。窗口、草案不可见、幂等、跨项目、GC |
| 同文件 DisabledByDefault、L0SkipsQASessions、FilterRejectProducesNothing、MalformedExtractSilentSkip、FunnelTelemetry 与 FunnelTelemetryErrors，`internal/skillstats/skillstats_test.go` | Task 4–6、8，A1–A5、E1–E3。精确计数、失败路径和本地统计隔离 |
| `cmd/seek/main.go:2208–2251`、`internal/skillcli/drafts_test.go:145–210,366–381` | Task 6–8，A5/C1/E1–E4。共享通知、headless、CLI 输出和零 Go 门禁 |
| `internal/tui/{commands,distill,distill_skill}.go` 及 dry-run、审阅队列测试 | Plan 3 交付 F1–F3 与 A5 的共享能力。Plan 5 负责真实 TUI 路由、项目记忆及流式守卫、记忆与技能审阅、手动 90 秒提取、预览与三目录联合验收。手动技能 y/n/q 只写草案，预览仅 L0–L2、无记忆调用、无写入。Plan 4 负责渲染和输入基础 |

表中未带目录的测试文件均位于 `internal/skilldistill/`。实施签收时在本文末尾按编号追加实际 Rust 测试名、命令、平台、结果与偏差依据。

## Review Status

- 状态：已通过（已冻结）
- 计划基线：正文第 1–155 行，含末行 LF，SHA-256 `fb9824eb2d69a8ca42a0ef1c4a923aa93b208002603c19ed67244944de9ccaf3`。核对时将进度勾选还原为未勾选，排除本节与后续实施记录。
- 本次阶段：按用户要求临时重开完整评审
- 常规预算：完整评审 2/3，首次增量评审 0/2
- 后续阶段及本次实际轮次：原完整评审两轮，另行授权的本次完整评审两轮，未占用增量预算。
- 评审基线：§0 的 Rust `cefdbe5c97d8650f9717ca361c806a86e8c21d93` 与本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。按总纲、M3.2 B1–B3、D01/D05/D08/D10、M2 Schema 和 CLI 契约核对 §4 所列源码、测试及 `docs/prd/feature-skill-distill.md`。
- 功能覆盖：§4 映射到 Task 1–8、F1–F3、A1–A5、C1、E1–E4。Task 4、5 按 Rust 存储规则保留损坏文件和非空统计键，Task 7 按锁定版展示比值并沿用 M2 diff 预算。交互路由与手动审阅归 Plan 5。
- 完整评审覆盖及复核：已完成。第一轮核对功能、依赖、会话生命周期、落盘和验收设计。第二轮复核修正、任务先后关系、覆盖表、引用和 Rust 门禁。本次重开另核对 B1–B3 全部任务与本地实现、上游用例和依赖，复核了 F1–F3、A1–A5、C1、E1–E4 与下列三处修正。仅静态核对。
- 已解决 P0/P1：
  - P1-01　引文边界与提取内容可能不一致。Task 1、F1 按 `skilldistill.go:374–391` 区分正文渲染和首个结束标记，已核对截断与误命中反例。
  - P1-02　共享入口可能丢失客户端、统计写入器或退出时遗留任务。Task 4–6、A1/A5 对照 `session.rs:404–471,565–605,1091,1234–1262` 明确注册、诊断、取消和等待，已核对创建、恢复、重置和异常出口。
  - P1-03　上游 L0/L1 空名会被 `skillstats.rs::validate` 拒绝。Task 5、8 按 M2 Schema §5.2 使用 `(session)`，已核对 A3 与 E2 的分层聚合及调用统计隔离。
  - P1-04　阶段概述的百分比可能导致 CLI 输出不符。Task 7、C1 依据 `internal/skillcli/drafts.go:198–224` 明确原值分档、两位小数展示、差异方向与空行，已核对两种输出入口。
  - P1-05　调度验收提前依赖真实批次，并发请求可能错配固定顺序响应。Task 4–5、8 增加屏障替身和按请求响应的测试方案，已对照 `tests/support/{host,mock_http}.rs` 复核独立验收、并发与超时清理。
  - P1-06　Task 1、F1 按 `skilldistill.go:379–391` 隔离会话渲染，确认清单和记忆中的标记无法截断证据。
  - P1-07　Task 2、F2 按 `skilldistill.go:569–581` 采用逐字符简单小写，明确希腊字母与带点大写 I 的查重向量。
  - P1-08　Task 5、8 的 A2/E2 按 `internal/session/session.go:138`、`auto.go:292–317` 和 Rust `session/store.rs:630–692` 核对精度差异。Rust 用相邻左闭右开秒级窗口避免漏掉扫描后同秒发布的历史，计数、天数和状态字段不变。
- 未解决 P0/P1：无
- 延后 P2：无
- 最终开工结论：具备开工条件

## 实施覆盖与本地验证

实施基线为 `cefdbe5`。开发与验证平台为 macOS arm64，工具链为 Rust 1.90.0。以下编号承接 §4 的本地上游锚点。模型与会话测试使用 Rust 替身、回环服务和临时目录。

| 编号 | 实现与实际验收用例 |
| --- | --- |
| F1–F3 | [提炼模块](../../../crates/arbitrate-agent/src/skilldistill/mod.rs) 与 [skilldistill](../../../crates/arbitrate-agent/tests/skilldistill.rs)。`gate_counts_non_system_messages_and_calls`、`parser_distinguishes_bad_payloads_and_bad_candidates`、`extraction_checks_evidence_and_l2_without_filtering`、`novelty_thresholds_apply_before_display_rounding`、`filter_sends_only_flagged_bodies_and_parses_explicit_verdicts` 和 `renders_legal_skill_markdown` 等 9 项通过。围栏后的说明不属于 JSON，围栏内的尾随垃圾报错。 |
| A1 | [项目周期](../../../crates/arbitrate-state/src/skill_distill_state.rs) 的 5 项存储测试、[调度器](../../../crates/arbitrate-agent/src/skilldistill/auto.rs) 的并发派发测试和 [cadence](../../../crates/arbitrate-agent/tests/skilldistill_auto/cadence.rs) 的开关、回拨、七天边界、发布失败重试均通过。 |
| A2–A4 | [批处理](../../../crates/arbitrate-agent/src/skilldistill/batch.rs) 与 [skilldistill_auto](../../../crates/arbitrate-agent/tests/skilldistill_auto.rs) 的 window、deadlines、telemetry、drafts 等模块，含 A1 共 20 项通过。`window_caps_before_loading_and_leaves_the_current_second_for_next_batch` 覆盖同秒晚提交，`same_name_published_after_listing_strengthens_the_winner_once` 在列出和写入之间发布同名草案，确认只强化一次且不覆盖原文。 |
| A5 | [共享会话](../../../crates/arbitrate-agent/src/session.rs) 与 [shared_start](../../../crates/arbitrate-agent/tests/session_runtime/skill_distill.rs) 验证创建、恢复、热换技能、无盘和未知版本告警。session_runtime 共 26 项通过。 |
| C1 | [草案详情](../../../src/cli/subcommands/skill.rs)、[cli_skill](../../../tests/cli_skill.rs) 与 [缓冲入口](../../../tests/cli_subcommands_buffered.rs) 分别通过 12、5 项测试，含原值分档、遮蔽、差异方向、相同文本和预算限制。 |
| E1–E3 | [cli_skilldistill](../../../tests/cli_skilldistill.rs) 6 项通过，含隔离的 host 子进程入口。覆盖三种输入、恢复、跨批独立来源、旧目录隔离、前台先结束与 `--no-save` 三目录快照。 |
| E4 | Task 8 所列本地命令全部退出 0。默认与全 feature 依赖图各 9 项通过。格式、工作区检查、严格 Clippy 和完整工作区测试均通过。 |

`cargo test --workspace --locked -- -q` 的主测试摘要合计 1463 通过、0 失败、7 忽略，未重复计入 9 次子进程结果。忽略项为既有升级辅助进程入口、fixture 清单和 Unicode 表生成、4 项手动在线测试。新增测试无忽略。未运行远端 CI，尚未归档或合并。详见[本地代码评审](../../reviews/m3-plan3-skilldistill-code-review.md)。
