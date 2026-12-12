# M2.2（下）内置工具与 MCP 执行计划（Plan 5 / B2–B3）

> 状态为 r6，已按复评修订。基线为 `main @ efbdf41`（PR #15），Plan 4 冻结实现为 `bbe6800`，批 A 已签收。
> 上游固定为本地 Seek 的 `cb27b90d2979f5f840526100b28ade586d034df9`。本机使用 `UPSTREAM-REFERENCE.local.txt` 覆盖路径，其他环境按 [UPSTREAM-REFERENCE.txt](../../../UPSTREAM-REFERENCE.txt) 定位。Go 源码、同包测试和 PRD 仅供静态核对。

Plan 5 在 `arbitrate-tools` 交付 B2 的 24 个内置工具与 B3 的 MCP 配置、stdio 客户端和动态工具桥。完成后，Plan 6 可以注入 Agent 回调并消费冻结的工具列表，Plan 7 可以在 CLI 接入 `-tools`、项目信任和会话收尾。

## 基线与约束

- 阶段范围与验收以 M2 §B2–§B3、Schema §6/§8/§9、测试矩阵的 `#2/#4/#5/#9/#10` 及 D01–D20 为准。行为映射从迁移索引 §3 所列本地 Go 路径起读。[M2 阶段规划](../../plans/m2-headless-agent.md) · [Schema](../../m2-state-schema.md) · [测试矩阵](../../m2-test-matrix.md) · [技术决策](../../DECISIONS.md) · [迁移索引](../../MIGRATION.md)
- 使用 Rust `1.90.0`、edition `2024` 及锁定构建。优先复用 workspace 依赖，补充已有依赖边时只更新对应 manifest 和 lockfile。新增外部依赖须明确需求、回查 [依赖图测试](../../../tests/dependency_graph.rs) 与 Linux musl 门禁。工具层内部依赖限于 `core`、`state`、`deepseek`，TLS 使用 rustls，`serde_json` 保持默认稳定键序。
- 保持冻结资产、`callbacks.rs`、`spawner.rs` 及其既有契约；复用 `ApprovalRequest`、`AskQuestion`、`Snapshotter` 和 `CostSink`。保留 `SEEK_*` 环境变量、工具名大小写及 `permission denied`、`[repeat-guard]`、`[plan: approved]` 等协议标识。产品文案和数据路径使用 `arbitrate`、`~/.arbitrate` 与 `.arbitrate`。
- 工具从 `ExecContext` 取同一会话的权限策略与取消信号，最终参数只经 `Registry::dispatch` 或 `dispatch_stream` 执行。`PlanAnalyze` 的效果判定与 `is_read_only()` 的并发调度归类独立。可能发起外部效果的工具在发起前检查取消。工具以严格参数 DTO 解析，按各任务限制输出和错误预览长度。截断落在 UTF-8 字符边界。`Skill` 和按名召回交付完整正文，概要与错误信息仍执行相应预算。
- 每个任务先写能通过公开入口触达的 Rust 行为测试，确认缺失行为导致失败，再实现并运行定向测试。使用临时目录、注入时钟或进程替身、回环 HTTP 和 `mcp-mock`。测试期望从契约推导，Go 测试原文用于核对场景。

## 任务顺序与接口归属

1. B2 的文件工具先建立会话共享的观测存储、路径授权和快照接线。进程与引用工具复用 Plan 4 的 `bgjob`、`sandbox` 与 `lspclient`。Provider 和交互/状态工具可分别推进。
2. B3 从配置门控和 stdio 客户端并行开始，桥接任务在这两项完成后接入注册表。I1 的完整会话组装和冻结验收在 24 个静态构造入口可用后执行。
3. 主实现者与各模块任务同步维护 `lib.rs` 和 `tools/mod.rs`。每个任务引入首个红测时同步接入被测模块与构造入口，让已有 `Registry` 可以派发该工具并因缺失行为失败。共享模块声明由 I1 负责串行合入，随各任务生效。
4. F0 先确定文件和子进程共用的权限代次复核入口，F1/F2/P1 使用同一契约。FIM 的 provider 用例可独立推进，与实际 `edit` 配合的应用验收在 F2 完成后运行。

| 责任阶段 | 交接内容 |
| --- | --- |
| Plan 5 | 工具实现、工具层依赖注入与会话组装、Plan Markdown 快照和纯函数恢复、MCP 配置门控与协议桥；调用方能取得并关闭会话拥有的 MCP 连接。 |
| Plan 6 | 注入审批/计划事件与记忆观察回调，消费 Schema §6 的共享信任库并接线 MCP 提示段，持有会话运行资源，兑现最终参数受控派发、串并行调度和 `ToolExecEnd` 投影。 |
| Plan 7 | 将 CLI 的 TTY/管道、`-json`、`--no-save`、`-tools` 及信任提示状态映射到工具层，补齐 CLI 退出码、会话恢复和三目录无盘测试；在产品二进制接通 Linux Landlock trampoline。 |

## 实施决策

- 文件变更走同一授权句柄路径。新文件检查点需要在首次写入前验证共同父目录，在完成时绑定独占创建的文件身份。工作区外的 `write` 和 `edit` 均要求 `Yolo`，编辑 diff 受原文、候选文本和 LCS 矩阵三项上限约束。见 B2-F0、B2-F2。
- 分析态允许用户交互与独立 `think` 请求。对本地递归查询和引用片段限制读取范围。此阶段分析态禁用向 provider 提交源文件片段的 `fim_complete`。见 B2-F1、B2-P2、B2-N2、B2-S1。
- MCP 同名用户配置优先，`mcp_prompt` 分别按用户显式值、授权项目显式值和默认值求解。协议范围为锁定上游的一次启动发现，遇分页响应报告该服务无法完整装配。见 B3.1、B3.2。

## r2 评审记录

| 评审项 | 处理及必要性 |
| --- | --- |
| 文件和进程权限 | 开工前修正。等锁或启动进程前权限可能变更，需要复核。编辑要核对实际原文，递归查询沿用 `read` 的根授权。`monitor` 只接收后台 ID，LSP 源文件和启动路径须受限。见 B2-F0 至 B2-P2。 |
| Provider 调用 | 开工前修正。M1 的 `Done` 可携带失败，按正常完成处理会交付半截回答。FIM 应用提示需覆盖有内容、空白间隙和 EOF，输入读取和搜索返回均需可验证的预算。见 B2-N1、B2-N2。 |
| 用户决策与持久化 | 开工前修正。验证回调选项，防止恢复时重新激活已取消计划。安装审批绑定来源、实际目标和覆盖选项。自动记账及观察队列各自受保存态和工作流门禁。见 B2-S1 至 B2-S3。 |
| MCP 启动与生命周期 | 开工前修正。发现取消必须停止后续启动，写端在对端停读时仍受期限约束，连接回收和冻结表需要独立验收。见 B3、I1。 |
| 可保留的边界 | 工作区内编辑延续 Plan 4 直接授权。MCP 保持单页启动发现，提示先生成再应用白名单。真实信任库、Agent 事件和 CLI 模式仍分别由 Plan 6 与 Plan 7 验收。 |

## r3 复评记录

| 评审项 | 处理及必要性 |
| --- | --- |
| 检查点和进程的执行边界 | 必须修订。现有状态层在返回挂起快照前已执行恢复和捕获，工具端事后核对太晚。文件和进程均在各自产生效果的接口复核授权，失败的独占打开需要有明确的快照出口。 |
| 提案恢复 | 必须修订。首次批准前也可能调整或取消。重放需要保存实际执行参数，并区分未记录工作流和用户已退出工作流。 |
| 技能和记忆 | 必须修订。安装事务从加锁到回滚都要绑定获批目标，工具输出也要遵守私有暂存契约。自动记忆的入队与最终落盘分别验证保存策略和工作流。 |
| 子进程和工具联动 | 必须修订。Windows Bash 需要验证实际 shell 命令行语义，Windows MCP 需要验证直接启动。FIM 的应用指引通过真实 `edit` 入口验证。MCP 的分页与提示顺序保持 r2 的范围。 |

## r4 复评记录

| 评审项 | 处理及必要性 |
| --- | --- |
| Git 与 File CAS 检查点 | 必修。原 Git 回调会先等项目锁，File CAS 的门控覆盖不到它。分别在锁内复核授权，明确记录失败后的锁所有权，并让 edit 的快照前态与预览原文字节一致。 |
| 提案恢复 | 必修。已配对的损坏批准清空计划后需要明确工作流，避免继续执行或回退到更宽松的启动模式。明确重放参数行及 Plan 5–7 的验收归属。 |
| 技能安装与前台进程 | 必修。在安装锁等待及发布边界重新检查授权并报告真实提交结果。前台工具的 future 被丢弃时也要把终止请求交给进程所有者。 |
| MCP 与 provider 边界 | r3 的装配、单页发现和 provider 投影分工可保留。补明授权结果携带的 CWD 是启动目录，Windows 有歧义的相对命令路径返回单服务诊断。 |

## r5 复评记录

| 评审项 | 处理及必要性 |
| --- | --- |
| 提案结果配对 | 必修。持久化消息只校验调用 ID 非空，跨批回找可能采纳过期结果或丢掉复用 ID 的合法调用。按原 assistant 批次配对并覆盖两种情况。 |
| 实施顺序 | 必修。当前 crate 尚未声明新工具模块，各任务需要即时接线才能运行自己的红测。共享声明在各任务生效，最终会话组装仍归 I1。 |
| webfetch 验收 | 补齐执行入口。私有传输替身需要在库单测中运行，集成测试负责公开派发路径。 |
| 其余范围 | r4 的检查点、安装事务、MCP 生命周期及阶段分工可保留。 |

## r6 复评记录

| 评审项 | 处理及必要性 |
| --- | --- |
| 已提交的计划决定 | 必修。现有会话修复会丢弃含未完成调用的整个末批，可能一并移除已提交的批准、调整或取消。S1 重放保留批内有效决定，Plan 7 验证修复、保存、再恢复后决定仍然有效。 |
| 调整后重新审批 | 必修。历史批准不能在 `PlanAnalyze` 阻断同一组步骤再次审批。去重限于仍然有效的当前执行态批准。 |
| 取消与已应用结果 | 必修。提案或步骤已生效时，丢弃其结果会让续作得到不同的计划状态。S1 明确应用前后的取消语义，Plan 6 验证取消收尾提交真实结果。 |
| 分阶段验收 | 必修。F1 独立验收观察状态，F2 验收实际写入拒绝。P1 在 crate 内测试私有启动接缝，B3 在独立测试前备齐冻结查询和所需依赖 feature。 |
| 语义引用输出预算 | 必修。长路径的位置本身也会耗尽输出预算。P2 同时执行位置数量与字节硬上限，并覆盖片段缺失和长路径截断。 |

## B2 内置工具

### B2 文件、进程和仓库工具

锁定上游 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。下表中的 Go 路径以该提交的 `internal/tools/` 为根，PRD 路径以该提交的 `docs/prd/archive/` 为根。静态对照源码和 `*_test.go`，Rust 预期由阶段规格及下列已记明的偏差推导。测试使用临时目录、Rust fixture 和进程替身，全部经 `Registry::dispatch` 验证正常入口。

| 工具 | 调度 | `PlanAnalyze` | 会话依赖 |
| --- | --- | --- | --- |
| `read` | 只读 | 交给 `Kind::Read` 同一锚点检查 | `fsobserve::Store`、读配置 |
| `grep` / `list_dir` | 只读 | 允许已验证的工作区内查询 | `ExecContext` 的 CWD |
| `write` / `edit` | 串行 | 拒绝 | 共享观察存储、可选文件检查点、`Kind::Write` / `Kind::Edit` |
| `bash` | 串行 | 仅受控 PATH 内的零进程可执行文件查询 | `Kind::Bash`、共享 `bgjob::Manager`、宿主环境与可选沙箱 |
| `monitor` | 串行 | 允许观测现有作业，拒绝 `kill` | 与 `bash` 共享 `bgjob::Manager` |
| `git` | 只读 | 仅通过本地查询 argv 审计的形态 | `Kind::Git`、受控直接执行器 |
| `references` | 只读 | 允许通过会话语言服务查询 | `lspclient::Manager` |

静态工具以 `const &str` 持有 schema，使用 `registry::unmarshal_strict`、`missing_field` 和可识别的 `ToolError`。缺字段、未知字段、错型和非对象走统一错误契约。此组九个工具均非流式。文件工具的相对路径锚定到 `ExecContext::policy()`，读和写使用 `PreparedTarget::physical()` 作为会话观察键，测试禁止修改进程全局 CWD。分析态的文件打开与目录枚举以实际使用的目录句柄复核当前工作区边界，包含 `read` 的浅列表和 `references` 的源文件及片段。B1 通用接口保持兼容，扩展与 F0 的平台边界统一复核。阶段配置由宿主传入，构造工具时零 I/O。只读调度属性与 `plan_analyze_check` 独立，后者验证最终参数。注册表与执行侧复用同一参数解析规则。

#### 任务 B2-F1 读取、搜索与目录

**涉及文件**

新建 `crates/arbitrate-tools/src/tools/{read,grep,listdir}.rs` 和 `crates/arbitrate-tools/tests/file_reads.rs`。递归走访所需的授权句柄扩展由 F1 与 F0 共同复核，复用 B1 的平台路径原语。该组共享会话观察存储的构造接口与 F2 联审。

- [ ] 先写 Rust 定向测试。从 schema、分页边界、递归及输出上限开始，另用临时 CWD 验证所有入口和互不污染的两套会话。
- [ ] `read` 接收 `path,offset,limit`。复用 `Config::read_max_limit()` 和 `read_whole_read_bytes()` 的默认值（分别为 200 行和 32 KiB），`offset` 从 1 开始，省略/零折为默认，负数与超配置的 `limit` 错误。32 KiB 阈值以内整读，显式 `offset` 仍生效。严格按 `Kind::Read` 获取 `PreparedTarget`，由 `open_read_or_list_dir_verified` 返回同一文件句柄或句柄级浅目录列表。文件读取跳过换行、兼容 CRLF，读取到尾标明 EOF，分页带下一偏移。目录默认隐藏点文件、目录项优先并带大小与 `list_dir` 指引。
- [ ] `read` 按句柄检测二进制，遇 NUL 或非 UTF-8 拒绝并给出指引。流式有界地跳过超长行，单行 1024 B 后报告省略。渲染总上限 64 KiB，保留头尾、标注省略并保持 UTF-8。只有从第一行读到 EOF 的完整结果记 `observe_token`。完整扫描但有单行或结果级省略记 `note_elided_token`，局部窗口、二进制和失败不更新观察。读前、读后使用同一打开句柄的 token 比对，变化时不背书。
- [ ] `grep` 接收 `pattern,path,context_lines,fixed,ignore_case,max_matches`。区分缺省上下文 3 与显式 0，按 schema 的 0–10 检查最终 `context_lines`。匹配配额按命中行计，缺省 20、上限 200。支持单文件、递归目录、glob 与 `**`，返回确定性文件/行排序，合并重叠上下文并区分命中行。递归跳点文件及 `.git`，显式隐藏根按同一作用域判定。`grep` 与 `list_dir` 用 `Kind::Read` 授权实际根（glob 使用通配部分之前的固定根）。逐级走访保留根句柄约束，忽略链接/重解析点，glob 只匹配已验证的相对条目。分析态枚举或读文件前复核目录句柄仍位于当前工作区内，目录移出时停止查询。常规态工作区外使用与 `read` 一致的批准规则，测试拒绝时零目录枚举和内容回传。按 2 MiB 硬读限和二进制探测筛文件，按字符截断 240 字符，结果最多 16 KiB，配额或字节截断带相应提示。读取增长中的文件时仍执行硬限，遍历期间响应取消。
- [ ] `list_dir` 接收 `path,depth,show_hidden`。默认深度 1，上限 3，目录优先且组内按名称排序。显示目录/文件类型及文件字节数。默认隐藏点文件，递归跳过子目录链接，子目录不可读时标记并继续。超过 500 条时提示收窄。在深度 1 且可见子目录未展开时提示传 `depth=2`。
- [ ] 分别用 UTF-8 多字节、CRLF、空文件、页边界以及超长行/结果的 fixture 断言输出和观察状态。在独立会话中用同一个 `Store::plan` 验证局部窗口后为 `Unseen`、完整扫描但结果省略后为 `Elided`、完整且未省略后为 `Ok`。另测 500/501 条目录边界。实际写入联动在 F2 测试。

```sh
cargo test -p arbitrate-tools --locked --test file_reads -- -q
```

#### 任务 B2-F0 文件变更的跨层接线

以下三项在 F2 实现前接线或冻结契约，由负责跨层契约的主实现者统一复核。F1 可并行推进。

**涉及文件**

`crates/arbitrate-tools/src/permission.rs` 及现有平台分支、`crates/arbitrate-state/src/checkpoint/{git,snapshot,target}.rs`、`crates/arbitrate-state/tests/checkpoint.rs`、`crates/arbitrate-tools/tests/snapshotter.rs`。状态层只接收标准库句柄或本层类型，保持其 workspace 依赖边。

- [ ] **新建文件快照与锚定创建**。Plan 3 的 `snapshot_file` 要求父目录存在，`PendingSnapshot` 保存不存在目标的身份 `None`。现有 `finalise_snapshot` 会重新读取并验证这个身份，故直接采用 Plan 4 `PreparedTarget::open_create_new_verified` 后完成会失败。对应证据在 `crates/arbitrate-state/src/checkpoint/{snapshot,target}.rs`，其中现有 `write_snapshot_atomic` 通过内部发布器替换保存的身份。
  - 由 B1 路径所有者在 `permission` 中暴露经过授权锚点的父目录准备能力，复用平台逐段、无跟随创建。新增有门控的 state 捕获入口，在取得项目锁后、任何目标读取、待办恢复或 CAS/index 更新前同步复核本次授权。通过该入口核对 B1 提供的父目录、文件身份及存在性证明，首次目标变更前再次确认。state 只接收标准库句柄或本层类型，门控通过同步回调注入，保留旧入口行为。`edit` 的前态采用 F2 的硬读限，捕获原文字节须与本次 diff 所用的预览前态一致，写入前仍从实际写句柄比对原文。锁内捕获不符时中止，即使实际写入前原文已被改回。
  - 启用 File CAS 且具备捕获资格时，普通记录 I/O 失败若能确认索引未留下无主的挂起记录，可发出告警并沿用已取得的项目锁完成经验证的工作区写入。锁保持到工作区变更与状态收尾均结束。项目锁获取失败、挂起状态不明、`MissingAfterSha`、`RecoveryRequired`、权限和目标身份错误中止本次写入。禁用检查点或 state 明确返回不适用时沿用原本的无快照路径。注入记录错误并让另一管理器排队撤销，验证它只能在该写入和收尾完成后获得锁。
  - 新建目标先取得必要授权，再在持有项目锁的已验证父目录准备路径中逐段创建缺失父目录，捕获目标不存在的前态，最后通过同一个父目录句柄独占创建目标。目录准备和捕获共用一次项目锁，首次创建目录前复核授权与取消。B2 创建入口保留独占创建系统调用返回的结构化冲突原因，和父目录准备错误分开。B1 原公开入口保留现有错误表现。关闭检查点时仍经同一 B1 目录和文件句柄路径。
  - 由 state 所有者提供调用级完成接口，接收工具独占创建得到的活 `File`，仅允许属于该管理器且前态确实不存在的 pending 绑定一次新身份。调用 state 既有跨平台原语从活句柄取身份，与所捕获路径下的当前普通文件核对，并复核父目录，随后沿用现有完成流程。更换成同内容的另一文件也必须拒绝。留用原有 `write_snapshot_atomic` 供已依赖它的状态调用者使用。
  - 工具从同一 B1 句柄获取新身份，连接状态层完成接口。沿用 M2.0 `Snapshotter` 的公开签名及 Plan 3 调用级适配，已有文件在首次写入前核对准备目标、快照前态和实际写入句柄的身份，随后沿用原完成入口。开启或禁用检查点时都用同一 B1 变更路径。保留 state 对工作区外和项目元数据路径返回无快照的规则。通过真实 state 集成验证新建含父目录、在捕获和独占创建之间的竞争、相同内容替换、链接/重解析点和失败后重启处理。
  - 通过 Rust 集成用例断言同一会话的新建快照必须含有效 `after_sha`，在管理器重开后 `undo` 确实移除新文件、`redo` 确实恢复。状态层完成报错与文件实际写入成功分别报告，保持 best-effort 语义。

- [ ] **编辑预览与 CWD 越界**。阶段 B2 的 `write` 描述限定 CWD 外非 Yolo 拒绝。Plan 4 的通用 `Policy::pref_gate` 在 Ask 下可交互批准越界，`PlanExecute` 预批也可能提前放行。本组在 B2 预检处用同一 `PreparedTarget` 限定跨目录准入，仅 Yolo 可写入 CWD 外部。编辑须在读取和产生 diff 前完成越界检查，且最后仍运行正式 `Kind::Edit` 授权。保留工作区内直接授权，验收同一 diff 出现在 `Action.display.diff`、其投影 DTO 及工具结果。交互展示可沿用该字段。
  - 给 B2 文件变更提供携带策略代次和 CWD 锚点的调用级授权结果。检查工作区外是否为 Yolo 与最终授权使用同一策略快照。工作区外预读及提交 diff 或返回候选诊断前也复核该快照，撤权后只交付拒绝信息。审批以后、准备父目录前及获得检查点锁之后的首次文件变更之前，重新验证授权代次、目录身份及取消状态。保持 B1 通用路径入口兼容，复核环节禁止重复触发 `on_destructive` 或重复审批。
  - 增加 Ask、Deny、Yolo、PlanExecute 预批和 PlanAnalyze 交叉测试。断言预检拒绝时零文件预读、零 diff、零快照。用真实项目锁和同步屏障，分别卡住 Git 检查点和 File CAS 捕获，在等锁期间切换偏好、工作流、CWD 或取消。释放锁后，对尚未放行的路径断言无 runner 调用、恢复、索引更新、目录创建、目标写入或重复审批。锁文件使用 state 已有生命周期。

- [ ] **调用元数据与注册交接**。`ExecContext` 当前仅含策略和取消信号。B2 的单次调用适配器允许空工具调用 ID（锁定 Go 写/编辑均如此），不伪造 ID。后续若从 Agent 执行真实关联 ID，按需求为宿主添加明确入口并复用本次适配。
  - Plan 5 注册汇总单测对该组断言九个静态名称、Schema 可解析、稳定字节、只读属性和 PlanAnalyze 特批。
  - Plan 6 消费已冻结 registry 和会话依赖。Plan 7 从配置注入读取限制、shell 环境清理选项、选配 sandbox、可选 checkpoint，并完成 Linux 产品 trampoline 端到端验收。
  - Plan 5 为 write/edit/会启动进程的 bash 接线每轮 Git 检查点。B2 授权完成后取得调用级许可，再在会话持有的阻塞任务内将操作转为现有 `ActionSummary`，调用有门控的 Git 检查点入口。入口在取得项目锁后、运行任何 Git 命令或恢复事务前验证该许可，撤权、取消时退出且不消耗本轮检查点机会。结束并释放 Git 锁后，才进入 File CAS 或子进程启动边界。既有 `Policy::check` 和 `set_on_destructive` 接口保持兼容，B2 的新授权入口不重复触发旧同步回调。Plan 6 每轮开始调用 `on_pre_turn`，Plan 7 按配置注入同一会话管理器，`--no-save` 不接自动检查点。用 runner 替身验证同轮去重、跨轮重新启用、拒绝或零进程查询无记录。参照锁定 Go `cmd/seek/main.go:1399–1403`。
  - `monitor` 的分析态观测许可允许已有会话的内存输出游标推进。拒绝修改进程状态的 kill。锁定 Go `monitor/monitor.go` 无独立 policy，批 B 对分析态效果未单列，本次明确该新增工作流边界。
  - `references` 的只读许可采用 `feature-lsp.md` §4 D7 的固定、受信语言服务，覆盖首次冷启动的真实替身握手。不把 `bash` 的零进程准入误用为所有只读工具的通用准入。

#### 任务 B2-F2 文件写入、精确编辑与检查点

**涉及文件**

新建 `crates/arbitrate-tools/src/tools/{write,edit,snapshotter}.rs` 和 `crates/arbitrate-tools/tests/{file_writes,snapshotter}.rs`。F1 的会话级 `Store` 与本组共用。检查点适配沿用 Plan 3 的调用级所有权。

- [ ] 先测新文件无需前读、同一会话 `read → write → write`、另一会话不能复用观察、权限拒绝零快照、文件被替换与排队期间策略状态改变。F1/F2 均就绪后，在 `file_writes.rs` 经注册表对一个从未观察的已有文件执行局部读，再派发 `write`，断言写入被拒且字节未变。对同一文件完成无省略整读后再派发写入，断言成功。
- [ ] `write` 接收 `path,content`，接受空文本。先经 `Kind::Write` 授权，再计算 `Store::plan`。`Unseen/Stale/Elided` 走 `fsobserve::explain`。需新建时通过 F0 提取的 B1 共同实现准备获准父目录，再独占创建目标。`open_create_new_verified` 复用这条路径。覆盖使用经同一 `PreparedTarget` 打开的普通文件 `FileIdentity`，同时校验 `Decision::matches_file`。到最后一次身份核对完成前保持原字节和模式。写完从已写文件句柄取 token 更新观察。
- [ ] `edit` 接收 `path,old_string,new_string,expected_replacements`，拒绝空旧串及无变化，期望数缺省或非正时为 1，空新串删除。先准备一次目标，防止通过预读错误、候选或 diff 暴露未经批准的越界内容，再用同一锚点有限读取。采用上游三阶匹配：非重叠精确计数、CRLF/CR 行尾归一、Unicode NFC。只有当前阶计数与期望一致才替换。CRLF 回退保留原文件行尾风格。NFC 回退明示重写为 NFC。精确分支保留无关字节。零匹配或数量不符时提供有界候选提示，不更改文件。照 `feature-edit-read-before.md` 决策，精确编辑不要求之前另调 `read`，以已锚定预读、匹配和写前身份校验兑现防盲改。
- [ ] 关闭 `docs/deferred.md` 的 LCS 内存项。原文和候选各限 1 MiB，另用检查算术限定 `(old_lines + 1) × (new_lines + 1) ≤ 1_000_000`，超出即返回引导 `write`/缩小编辑的错误。构造候选前也检查可扩张的替换大小，并以真实 diff 分行规则核算矩阵乘积。`core::diff::unified` 放入 `Action.display.diff`，交 `approve_prepared_path` 做 `Kind::Edit` 完整判定，同一个 diff 作为结果围栏。将 B1 原有的只写入口保留，为 edit 增加同一锚点的无截断读写打开方式。从这一个句柄复核文件身份及预览原文。变化时要求重新预读。匹配后从头写入并将长度设为候选文本长度，覆盖缩短和清空文件。成功时从同一写入句柄刷新 `fsobserve`，验证 `read → edit → write` 和 `edit → write`。失败或对象替换时保持拒绝盲写。`write` 仍按 Plan 4 的 O(1) stat 观测契约执行。NFC 若需新依赖，核对 `tests/dependency_graph.rs` 与锁文件，仅将依赖归入工具 crate。
- [ ] 保留 `callbacks::Snapshotter` 的 M2.0 签名。以 `CheckpointManager` 构造调用级适配器，按 `有门控的捕获 → 经锚点写入 → 按前态完成` 执行。先完成异步审批，再由会话持有同步写入任务直到真实结果已知。锁与失效检查按 F0 执行。写入已有文件前无截断打开再验证。独占创建确定未修改目标且原前态仍成立时取消快照。若独占创建原语直接返回目标已存在，在同一持锁捕获的父目录身份仍成立时取消本次新建记录。该分支以结构化的系统调用结果为证据，验收断言竞争方文件字节未变且后续捕获可继续。若已变更、结果不确定或父目录身份已失效，则保留未完成记录并报告。现有恢复重放处理撤销和重做事务意图，未完成的普通捕获沿用 `MissingAfterSha`。完成验证最多读取预期后态长度加一字节。写入成功而快照未完成时分别报告两种结果。
- [ ] 以场景 #4 验证真实 `CheckpointManager` 捕获既有文件和新建文件，断言对应 CAS/index/undo/redo 的实字节。用替身验证权限拒绝零快照、写前竞争保留对手文件、写中错误未误完成、取消失败保留记录以及无盘模式零检查点 I/O。在审批与写入之间另测同一文件对象在捕获时的内容和预览原文不同，断言无已完成的错误快照。覆盖目录替换、已存在和缺失目标。验证工作区外预读后撤销 Yolo 时，拒绝信息没有候选或 diff。分别通过 Windows/Linux/macOS 的原生测试确认权限、普通文件约束与锚定语义。

```sh
cargo test -p arbitrate-tools --locked --test file_writes -- -q
cargo test -p arbitrate-tools --locked --test snapshotter -- -q
cargo test -p arbitrate-state --locked --test checkpoint -- -q
```

#### 任务 B2-P1 前台命令、后台作业与观测

**涉及文件**

新建 `crates/arbitrate-tools/src/tools/bash.rs`、`src/tools/bash/{unix,windows}.rs`（Linux 与 macOS 复用 Unix argv，按已有 sandbox/bgjobs 平台分支处理差异）、`src/tools/monitor.rs` 及 `crates/arbitrate-tools/tests/shell_jobs.rs`。两工具构造时均接收同一个会话作业管理器。

- [ ] 先写替身测试，覆盖批准、拒绝、已取消、分析态查询、沙箱配置不可兑现、前台超时、后台关联监控。执行模式下拒绝分支必须零进程调用，分析态全部形态均零进程调用。
- [ ] `bash` 接收 `command,timeout_ms,run_in_background`。`PlanAnalyze` 仅接受单个受限名称的 `command -v <name>` / `which <name>`。所有工作流中标为 `Action.read_only` 的调用都从 Rust 的零进程查询直接返回。忽略空/相对 PATH 项及当前目录的隐式查找，按平台检查执行位或明确的 Windows 可执行扩展。分析态带后台标志、额外参数、构建与包操作等拒绝并提示 read/grep/list_dir/git。实际 shell 分支一律以非只读的 `Kind::Bash` 决策。M4 的额外命令守卫可由宿主注入，autopilot 保留在 M4。
- [ ] 执行模式使用批准时的策略 CWD，复用 `core::childenv::sanitized` 与精确变量名 passthrough，显式环境和关闭/空 stdin。Unix 使用 `bash -c`。Windows 以受信绝对路径选择 `cmd.exe`（默认）或 PowerShell，由平台适配按选定 shell 的规则提交命令行，沿用 B1 的同一进程树所有权和句柄隔离。现有通用 Windows argv 编码不直接用来传递 `cmd.exe` 的命令操作数。Windows 用原生 shell 与自有 fixture 检验对带空格路径、引号和非 ASCII 字符的命令语义，进程替身仍用来判断零启动。启用沙箱时先经 `sandbox::argv` 和能力检查，不能兑现时拒绝启动。Linux 产品入口 trampoline 实机验收归 Plan 7。
- [ ] 由前台和后台共用的管理器启动边界消费批准时的代次、CWD 和工作流，在创建操作系统进程前复核取消和权限。crate 内的库单元测试经私有启动接缝改变策略，走相同的授权到启动路径，验证 `reanchor` 或改为分析态时均零启动，审批和破坏性回调至多一次。`shell_jobs.rs` 经公开派发验收作业生命周期、输出和清理。
- [ ] 前台调用 `Manager::spawn_foreground`，超时默认 120s，上限 600s。超时或取消调用作业终止并保留管理器回收责任。取消映射 `ToolError::Cancelled`，超时保留输出与已知退出状态，未验证清理要显式回报。正常非零退出仍报告退出码、经过时间与合并后的 stdout/stderr。结合 `head_tail_snapshot`、字节总数和 `capture_gap_bytes()` 计算头尾重叠及真实省略，内容预算 32 KiB（首 8 KiB，尾部与标记共享余量），尽可能按行切分并处理无换行和 UTF-8 边界。已验证清理的前台任务在取出结果后释放缓存，清理未完成的条目继续由管理器持有。需要时附专用工具指引和沙箱归因。
- [ ] 前台调用的等待方被丢弃时，通过调用级清理守卫把终止请求交给进程所有者，仍由管理器收尾。用自有长运行 fixture 在保持会话存活的情况下丢弃已启动的前台调用，验证进程与管道得到回收。后台通过 `Manager::launch_process` 返回作业 ID，一旦向调用方交付 ID，生命周期与当前 turn 取消解耦。验收同时验证丢弃前台调用不会停止已交付的后台作业。会话结束调用既有 `shutdown`，回报仍清理失败的条目。
- [ ] `monitor` 接收 `job,action,timeout_ms,until_regex`，仅接受会话管理器已登记的后台作业 ID。通过后台专用查询或等效作用域检查接入。缺省 `poll`，返回状态及自前次读游标的输出、溢出字节和空输出占位。`wait` 调 `Manager::wait`，区分退出、正则命中、超时和取消，沿用字节正则和时限。只有显式 `kill` 会终止作业，发出终止请求前复核当前工作流。重复终止已退出作业幂等，真实报告状态和退出码。取消 wait 不终止作业。验收覆盖未知和前台 ID、错误正则、游标推进、清理失败可见，以及调用期切到分析态后拒绝 kill 且作业仍在运行。对前台 ID 的三个动作均验证零游标变化及零终止请求。

```sh
cargo test -p arbitrate-tools --locked --lib -- -q
cargo test -p arbitrate-tools --locked --test shell_jobs -- -q
cargo test -p arbitrate-tools --locked --test bgjob -- -q
cargo test -p arbitrate-tools --locked --test sandbox_trampoline
```

#### 任务 B2-P2 Git 查询与语义引用

**涉及文件**

新建 `crates/arbitrate-tools/src/tools/{git,references}.rs`、`crates/arbitrate-tools/tests/{git_tool,references_tool}.rs`。Git 注入可记录 argv、环境、CWD、取消的执行替身，引用沿用会话级 `lspclient::Manager` 与测试 launcher。

- [ ] 先写 Git argv 审计表驱动测试。固定本地形态的正向例和拒绝案例所有首入参、修订版本/路径边界及未知选项。拒绝和取消均验证执行器调用数。在临时仓库用真实本地 Git 检验批准形态和查询前后工作树、引用、索引字节。远程分支仅用替身验证。
- [ ] `git` 接收 `subcommand,args,max_lines`，通过 `Kind::Git`，按子命令用允许列表生成直接执行 argv。候选覆盖 `log/diff/show/status/blame/branch/tag/rev-parse/ls-files/ls-tree/cat-file/shortlog/describe/reflog` 的已审计查询。`branch/tag` 的位置过滤值须有显式查询修饰，`reflog` 只接受查询模式。解析参数元数和 `--` 边界，拒绝未知或有外部效果的形态。首参数重复子命令时按上游自动去重并回报提示，再审计实际 argv。`ls-remote` 仅允许执行态明确审计过的远程查询，不变更仓库，`PlanAnalyze` 一律拒绝。
- [ ] Git 执行绑定通过权限检查的 CWD，启动前复核工作流与取消。关闭外部 diff、textconv、pager、fsmonitor、可选锁及本地查询的隐式联网。清除能重定向仓库、改变配置来源或选择外部助手的环境项。对仓库配置、属性或对象状态导致副作用不可排除的查询拒绝启动。验证受控测试仓库不能通过配置触发助手，分析态可接受子命令确实在本地完成。限时 30s，退出失败向调用方返回精简诊断。以有界方式收集输出，缺省 100 行、上限 500，超长单行也受字节预算并显示加注。
- [ ] `references` 接收 `file,line,symbol,character`。调用前检验 1-based 行与列，至少有符号或列。省略列时找该行第一个符号，将前缀换算成 UTF-16 code unit，再以 0-based `Position` 调用 `Manager::references`，显式列直接减一。`CallOptions` 传入当前取消与查询时限。用 `uri_to_path` 处理 URI 与转义，项目内显示相对路径，行列输出 1-based。位置保持服务顺序、最多 50 条，按文件缓存有界片段，片段不可读时保留位置。上游 MVP 的 UTF-8 字节列偏差由 UTF-16 测试固定。
- [ ] 引用源文件通过 `Kind::Read` 与 `PreparedTarget::open_read_verified` 读取。用同一已验证句柄有界读取 UTF-8，超过 1 MiB、非 UTF-8 或查询位置非法时在 LSP 启动和 `didOpen` 前报错。在 64 KiB 总预算内先保留服务顺序中的完整位置行，最多 50 条。预算计入省略提示，长路径耗尽预算时保留更短的位置前缀并标注省略。余量用于片段，片段仅在当前 `Kind::Read` 直接允许的范围内锚定读取，跳过需单独询问的路径。会话通过 B1 的 launcher 注入固定语言服务及受信的绝对可执行文件，拒绝空或相对 PATH 项，模型参数只选择来源位置。缺语言服务、超时、未知语言或协议故障返回结构化 grep 降级，真正取消保持工具取消语义。用 Rust 替身验证 URI 转义、emoji 前后的坐标、显式列、空结果、51 条、长路径使不足 50 条即达到字节上限、超限或增长中的源文件、片段缺失、未受信的可执行路径、启动失败与取消。

```sh
cargo test -p arbitrate-tools --locked --test git_tool -- -q
cargo test -p arbitrate-tools --locked --test references_tool -- -q
cargo test -p arbitrate-tools --locked --test lspclient -- -q
```

#### B2 文件与进程行为验收映射

| 锁定上游测试或设计锚点 | Rust 验收落点 |
| --- | --- |
| `read/read_test.go::TestRead_DirectoryDegradesToListing`、`read/read_improved_test.go::TestRead_SmallFileReadWhole, TestRead_ObservedOnlyOnFullRead, TestRead_ResultElidedFullReadDoesNotVouch, TestRead_LineElidedFullReadDoesNotVouch` | `file_reads.rs` 验证同句柄浅列表、整读与窗口、EOF、行与结果级省略、观察状态。加二进制拒绝用例落实 B2 Rust 边界。 |
| `grep/grep_test.go::TestGrep_Glob_DoubleStarGoFiles, TestGrep_DotPath_WalksCwd, TestGrep_Directory_SkipsHidden, TestGrep_ZeroContext, TestGrep_HardBytesCap` | `file_reads.rs` 验证普通路径和 glob、递归过滤、显式 0、匹配/字节上限和 UTF-8。 |
| `listdir/listdir_test.go::TestListDir_RecursiveDepth2, TestListDir_DirsBeforeFiles, TestListDir_DefaultDepthNamesRecovery, TestListDir_HiddenSubdirNotCountedForHint` | `file_reads.rs` 验证确定顺序、显隐、恢复提示以及 500 条边界。 |
| `write/write_test.go::TestWrite_ReadThenWrite_Integration, TestWrite_StaleFileIsRefused, TestWrite_GuardRunsAfterPermissionCheck, TestWriteGuarded_ExclusiveCreateRefusesRaceWinner, TestWriteGuarded_PreservesExistingMode` | `file_writes.rs` 验证策略先于防盲写、盲写状态、更新后的 token、已存在与新建目标竞态、原权限。 |
| `edit/edit_test.go::TestEdit_AmbiguousMatchAtomic, TestEdit_CRLFFallback_MultiLineNeedle, TestEdit_NFCFallback_NFCNeedleOnNFDFile, TestEdit_ExactPreservesBytes, TestEdit_SuccessResultWrapsDiffInFence`、`feature-edit-read-before.md` 决策段 | `file_writes.rs` 验证不另需 read、精确/行尾/NFC、权限字段与返回相同 diff、竞争、LCS 双限和成功后更新观察。 |
| `feature-checkpoint.md` §3.2、§5、§6 和 M2 场景 #4 | `snapshotter.rs` 验证一工具调用一前态句柄、先捕获后写、取消/失败恢复、CAS/撤消/重做。 |
| `bash/bash_test.go::TestBash_PinsWorkingDirectoryToPolicy, TestBash_PreservesVerdictAtTail, TestBash_EnvPassthroughRestoresNamedVar, TestBash_ContextCancel_KillsProcess`、`bash/bg_test.go::TestBash_Background_IgnoresTurnCtx`、`feature-sandbox.md` §3–4 | `shell_jobs.rs` 验证 argv、真正头尾且无重叠、凭据隔离、后台独立与回收、沙箱不足拒绝。Go 的 shell 分支与只读分类按 Rust 阶段契约替换，零进程用例覆盖该偏差。 |
| `monitor/monitor_test.go::TestMonitor_Wait_UntilRegex, TestMonitor_Wait_CtxCancel, TestMonitor_Kill_AlreadyExited, TestMonitor_DroppedOutput` | `shell_jobs.rs` 验证增量/溢出、等待取消和退出状态。补分析态 effect 检查。 |
| `git/git_test.go::TestExecute_LogAllowed, TestExecute_DiffAllowed, TestExecute_StatusAllowed, TestExecute_DuplicateSubcommandArgAutoFixed, TestExecute_DefaultLineCapIs100, TestWhitelist_NetworkReadException` | `git_tool.rs` 验证本地 argv 允许列表、输出、工作流拒绝零进程、静态外部效果防护。按 Rust B2 用子命令查询规则收紧上游全局拒绝表。 |
| `references/references_test.go::TestRefs_PositionNormalization, TestRefs_ExplicitCharacter, TestRefs_FormatsLocationsWithSnippet, TestRefs_OutputCap, TestRefs_MissingBinary, TestRefs_CtxCanceledPropagates`、`feature-lsp.md` §4 D2/D7 | `references_tool.rs` 验证真实工具 dispatch、字符位置、选定语言、片段、降级、取消与 50 条上限。 |

#### 定向边界用例

- [ ] `read` 的完全读文件正好在阈值和刚超阈值。精确到最后一行无需探测请求。输出达到 64 KiB 边界且 UTF-8 合法后，再通过 `write` 确认该观察结果是否足够授权覆盖。
- [ ] `grep` 用循环目录链接、超大文件以及增长中的普通文件锻炼遍历及尺寸保护，匹配与上下文剪裁不影响 1-based 行号。
- [ ] Bash 用累计输出分别落在 32 KiB、32 KiB + 1 和头尾两个窗口有重叠的位置，并覆盖大于两窗口和末尾失败标识。各场景确认公布的丢弃字节数与实际输出一致。
- [ ] Git 使用环境注入替身记录最终环境及 argv，同一受限查询用真实临时仓库复核无持久副作用。对分析态无法执行的输入只跑替身断言。
- [ ] 将实际运行的工具用例、平台与结果回填场景 #4、#9 的测试矩阵。Windows 交叉检查单记，原生 Linux/macOS/Windows 使用 runner 的实际结果。

```sh
cargo test -p arbitrate-tools --locked --test permission -- -q
cargo test -p arbitrate-tools --locked --test registry_repeatguard -- -q
cargo test --locked --test dependency_graph -- -q
```

### B2 网络读取、DeepSeek 专属调用与交互及状态工具

实现落在 `crates/arbitrate-tools/src/tools/`，测试放在 `crates/arbitrate-tools/tests/`，通过 `Registry::dispatch` 或 `dispatch_stream` 断言最终 JSON 参数、分析态门控及错误形态。参照锁定 Seek 提交 `cb27b90d2979f5f840526100b28ade586d034df9` 的 `internal/tools/` 实现及同目录测试，测试输入在 Rust 中构造。

- 对外名固定为 `webfetch`、`web_search`、`fim_complete`、`think`、`ask_user`、`propose`、`plan`、`Skill`、`skill_fetch`、`skill_commit`、`memory_recall`、`memory_remember`、`memory_amend`、`memory_archive`、`memory_observe`。各 schema 为编译期 JSON 常量。`webfetch` / `web_search` 为只读调度，`think` 支持流式，其余工具均进入串行调度。保持 `Registry::wire()` 的冻结排序。
- 复用 `Tool`、`ToolFuture`、`ToolError`、`unmarshal_strict`、`missing_field`、`ExecContext` 和 `PlanAnalyzeDecision`。严格解码 DTO 标注 `#[serde(deny_unknown_fields)]`，`ask_user` 按下述双形态兼容。权限统一使用 `ctx.policy()`，有外部 IO 的工具复用 `ctx.cancel()`。B2 工厂传入已规范化项目根、固定选项及按需读取的会话值。CLI 环境变量读取在 Plan 7。

| 工具 | `PlanAnalyze` 效果门控 |
|---|---|
| `webfetch`、`web_search`、`think` | 允许，沿用各自请求守卫。`think` 使用独立输入，效果限于本次 provider 请求与输出 |
| `ask_user`、`propose` | 允许询问，提案仅在独立用户批准后转执行态 |
| `Skill`、`memory_recall` | 允许读取，关闭遥测和记账 |
| `fim_complete`、`plan`、`skill_fetch`、`skill_commit`、`memory_remember`、`memory_amend`、`memory_archive`、`memory_observe` | 按 Plan 4 默认拒绝，provider 请求、步骤更新、暂存、入队及写盘均为零 |

工具是否注册、能否在分析态执行、能否并行调度各有独立断言。

#### 任务 B2-N1 `webfetch` 的防护与读取

**文件** `tools/webfetch/{mod.rs,validate.rs,render.rs}`、`tests/webfetch.rs`。提供 `WebFetchOptions` 与生产构造器。模块内的库单测使用私有解析器和单跳传输替身。公开集成测试经生产构造器和 `Registry::dispatch` 验证参数、权限、取消及被拒目的地的行为。

- [ ] 工具接受 `url`、可选 `max_bytes`，省略或零时为 `64 KiB`，其余只接受 `1 KiB..=256 KiB`。请求只使用 GET 与固定允许的头，拒绝 URL 凭据。分析态显式允许。默认 HTTPS，显式启用 HTTP 时仍执行全套守卫。默认 Web 端口集合为 `80/443/8080/8443`。整次调用 30 秒预算涵盖解析、连接、重定向和正文，取消终止当前操作。
- [ ] 初始请求和最多五次重定向逐跳校验，关闭客户端自动重定向。主机名每跳仅解析一次，IP 字面量直接分类。解析为空或任意候选地址属于环回、私网、链路本地、CGNAT、多播、未指定、广播或 IPv4-mapped IPv6 均拒绝该跳。传输只消费经校验的 `SocketAddr`，保留原始 URL 主机名供 TLS/SNI 校验和 HTTP Host，禁用环境代理，连接池不得复用前一跳的解析决策。Rust r1 强化沿用 B2 的全候选拒绝、映射地址、禁用代理和逐跳绑定，替代 Go `buildClient` 的选择与连接策略。
- [ ] 接受上游列出的文本和结构化 MIME。HTML 去除脚本、样式等非正文元素，保留块间段落、解码字符实体并归一化空白。JSON/XML/Markdown 等以文本呈现。对 identity 和 gzip 使用有界流读取，沿用上游透明解码语义。当前 workspace 的 reqwest 未启用 gzip，可复用已锁定的纯 Rust `flate2` 流式解码，接入前复查依赖图。正文上限按解码后字节数计算，编码输入也有独立读限，错误正文同样受限。恰到上限无需截断提示，多一字节才附提示，保证 UTF‑8 边界。HTTP/响应类型等失败用稳定的 `[webfetch: <category>]` 工具文本呈现，缺字段/错型/字节参数越界走 `InvalidArgs`，取消走 `ToolError::Cancelled`。正常结果保留最终 URL、状态、MIME 及正文。
- [ ] 库单测用合成解析记录与观测替身验证受限地址零传输、合法跳单次解析及连接绑定。用模块私有的本机 fixture 覆盖生产传输适配器，观察已批准连接、原主机名 TLS/Host、代理隔离以及响应 MIME、大小和取消。公开集成测试使用完整请求防护。回环正例的测试接缝留在库测试编译范围内。

| 上游行为锚点 | Rust 用例 |
|---|---|
| `webfetch/webfetch_test.go` `TestExecute_BodyTruncatedAtLimit`、`TestExecute_BodyExactlyLimitIsNotTruncated`、`TestExecute_RejectsMissingContentType`、`TestExecute_ContextCancelStopsRequest`，`webfetch.go::buildClient` 的透明压缩处理，`render_test.go` 正文清洗 | `webfetch::response_bounds_and_mime`、`webfetch::gzip_uses_decoded_byte_limit`、`webfetch::renders_text_without_hidden_elements`、`webfetch::cancel_stops_pending_io` |
| `webfetch/validate.go` / `validate_test.go` 与 M2 §B2 请求防护 | `webfetch::rejects_disallowed_destination_before_transport`、`webfetch::pins_each_approved_hop_and_keeps_hostname`、`webfetch::request_does_not_use_environment_proxy` |

```sh
cargo test -p arbitrate-tools --locked --lib webfetch -- -q
cargo test -p arbitrate-tools --locked --test webfetch -- -q
```

#### 任务 B2-N2 `web_search`、`fim_complete` 和 `think`

**文件** `tools/{websearch,fimcomplete,think}.rs`、`tests/deepseek_tools.rs`。注入现有 `arbitrate_deepseek::Client`、可选 `Arc<dyn CostSink>` 及 `think` 所需的实时模型/effort 查询函数。用同一取消桥连接 `CancelSignal` 与 M1 provider 的 `watch::Receiver<bool>`，在调用生命周期保活发送端，普通结束、取消和推送失败均释放请求/事件接收端，禁止额外叠加 M1 重试。

- [ ] `web_search` 校验 `query` 非空白且至多 128 Unicode 字符，`count` 省略或零时传 10，接受 `1..=50`。沿用 `Client::search` 固定端点，至多按请求数输出排序结果的编号、标题、可选站名及日期、URL、`summary`（空白时 `snippet`）。摘要最多 1200 字符，总输出至多 64 KiB，省略时标记。使用 provider 已验证的 RFC 3339 日期的日历部分。一次成功（含空结果、重试后成功）在有记账回调时只调用一次 `record_flat_cost(search_cost(1))`。该回调只累加会话内存成本，落盘由上层保存策略控制。最终失败零成本，普通 API 失败返回分类工具文本，取消映射 `ToolError::Cancelled`。分析态显式允许。
- [ ] `fim_complete` 接受 `path`、`before_marker`、可选 `after_marker` 和 `max_tokens`。前标记非空且全文件唯一，后标记在前标记之后唯一。传给 `FimRequest` 的 `prompt` 包含前标记，`suffix` 从后标记开始，省略后标记时 `suffix` 为空。`max_tokens` 非正数回退 256，超过 2048 限到 2048。模型取组装时指定的启动模型，空值由 M1 退回 `MODEL_V41_FLASH`。相对路径以策略 CWD 解析，复用 `Kind::Read` 授权和 `PreparedTarget::open_read_verified`。从同一已验证句柄有界读取，超过 1 MiB、二进制或非 UTF-8 的输入在 provider 请求前报错。拒绝空 choices，保留补全文本、usage 和应用提示。
- [ ] FIM 的 `edit` 指引固定用非空且唯一的前标记作锚。`old_string` 由前标记、实际间隙及可选后标记组成，`new_string` 使用同样标记，以补全文本替换间隙。没有后标记时，实际间隙是前标记之后的全部内容。若间隙和补全均为空，提示无需编辑。用真实 Rust `Registry::dispatch` 接入 edit 验证非空、紧邻标记及 EOF 三种应用场景，FIM 调用自身保持文件原样。
- [ ] `think` 接受非空 `task`、可选 `reflect` 和 `context`。使用 `ThinkingMode { kind: "enabled".into() }` 构建独立的 system/user 双消息请求，无历史消息或工具 schema。普通模式用规划提示，`reflect` 用评审提示。每次调用读取当前会话模型与 effort 一次，缺少模型才用 `MODEL_V41_FLASH`，effort 默认/关闭提升为 `high`，`high` 和 `max` 均映射 `max`。普通入口调用 M1 `chat` 并拒绝空 choices，流式入口调用 `chat_stream`，按原序转发 `ReasoningDelta` / `Delta` 为带 `reasoning` 标志的 `StreamDelta`。两者共享请求构建和结果格式，缓存内容按两段各 4000 字节保留 UTF‑8 前缀。
- [ ] `think` 流式仅在取得成功的 `Done { usage, finish_reason }` 后生成结果。M1 用 `stream_error:` 和 `decode_error:` 前缀标记异常终态，空结束原因和未收到终态的通道关闭也返回失败。推送失败向上传播，已取消的调用返回 `ToolError::Cancelled`。用本机 Rust HTTP 替身断言普通响应与 SSE 的等价结果、流中断后错误、推送失败以及普通入口无候选。上游分析流程使用 `think`，在分析态显式允许。分析态拒绝 `fim_complete`，零文件打开和 provider 请求。组装层仅在 DeepSeek 专属车道注册三工具，并应用 `web_search` 禁用开关。

| 上游行为锚点 | Rust 用例 |
|---|---|
| `websearch/websearch_test.go` `TestExecute_RendersTitleURLSummary`、`TestExecute_EmptyResults`、`TestExecute_HTTPErrorNoCost`、`TestExecute_Retries429ThenReportsCostOnce`、`TestExecute_LongSummaryTruncated` | `deepseek_tools::search_render_and_bill_only_success`、`deepseek_tools::search_validates_and_caps_summary` |
| `fimcomplete/fimcomplete_test.go` `TestFIMComplete_HappyPath`、`TestFIMComplete_BeforeMarkerNotUnique`、`TestFIMComplete_NoAfterMarker_EOFSuffix`、`TestFIMComplete_AfterMarkerMissing`，`cmd/seek/main.go:1558` 的启动模型绑定 | `deepseek_tools::fim_slices_and_preserves_file`、`deepseek_tools::fim_rejects_invalid_context_without_request`，覆盖启动模型、非空间隙、EOF 间隙、超过读限及无候选 |
| `think/think_test.go` `TestThink_ReflectUsesReviewSystem`、`TestThink_ExecuteStream_RoutesDeltasByKind`、`TestThink_ExecuteStream_PropagatesPushError`、`TestThink_TruncatesLongReasoning`、`TestThink_UsesCurrentModel`、`TestThink_EffortFromSession` | `deepseek_tools::think_uses_active_model_and_effort`、`deepseek_tools::think_compares_streamed_and_buffered_result`、`deepseek_tools::think_rejects_failed_or_missing_terminal`、`deepseek_tools::think_stops_after_push_failure_or_cancel` |

`cargo test -p arbitrate-tools --locked --test deepseek_tools -- -q`

#### 任务 B2-S1 `ask_user`、`propose`、`plan` 与场景 `#5`

**文件** `tools/{ask_user.rs,propose.rs,plan/{mod.rs,artifact.rs,reconstruct.rs}}`、`tests/{ask_user,plan_mode_tools,plan_snapshot}.rs`。通用 `askuser::Policy` 保留在 crate 根。按 B2 为提案提供 `Sink` 与可选的 `DuplicateChecker` / `ProgressReporter` / `ContextReceiver` / `ArtifactReporter`，为步骤状态提供 `plan::Sink`。Plan 5 接入录制替身，Plan 6 将回调转成 agent 事件和会话权限更新。

- [ ] `ask_user` 解析 v1 `question/header/options/multi_select` 与 v2 `questions`。非空 v2 数组优先，支持 1–4 问。单问也经 `Policy::ask_batch`（保留已有 batch-first 和单问回退），复用 `validate_question` / `validate_batch`。每问 2–4 选项、ID 唯一，拒绝用户自带的保留 ID `other`，转发 `header`、`description` 和 `preview`。v1 输出未包装的 `{chosen_ids,free_text,cancelled}`，空字段省略。v2 返回 `{answers:[...]}`，按问题顺序对齐。上游 `askuser.go:198` 的解码兼容 v1/v2 混合输入。`Mode::Disabled` 返回引导模型改用纯文本的问题提示。分析态显式允许。
- [ ] `ask_user` 和 `propose` 消费回调时复用 `validate_answer` 检查答案三态互斥，并逐问校验选中 ID 存在、无重复、单选只有一个值。提案的取消选项及 picker 内明确的 Esc 走用户取消分支。等待答案时若 turn 的 `CancelSignal` 已触发，结束当前调用并丢弃迟到答案。批量问答仍保持 Plan 4 的答案对齐和缺答补取消。提案使用能区分实际回答和默认补位的问答入口，回调无答或畸形时返回明确错误，审批、步骤和快照均无变化。Plan 6 分别验证 picker Esc、turn 取消和缺答。
- [ ] `propose` 在分析态显式允许，校验 `problem`、`steps`（1–20 条，每条非空且至多 200 字符）及可选 `why_now`。禁用交互时在调用去重、上下文或快照回调前返回工具错误，保持工作流、审批位、步骤及磁盘状态。交互去重仅在 `PlanExecute` 且比较对象为当前活动计划的有效批准时启用，按步骤顺序比较修剪首尾空白后的文本。命中返回 `[plan: duplicate]` 并跳过 picker/context 回调。进入或回到 `PlanAnalyze` 后，相同步骤仍交给用户重新审批。正常路径在询问前传递完整上下文，`approve` / `approve_batch` 分别传普通/批量标志，只在批准分支读取本次快照状态。`adjust` 与自由文本走调整回调并附既有进度摘要，`cancel` 和 Esc 走取消回调。仅显式批准结果以 `[plan: approved]` 开头。
- [ ] `plan` 持有 `Step` / `Status` 和零基 `Option<usize>` 内部游标，公开 `seed`、`clear`、`snapshot`、`restore`。参数 `action`、1-based `index`，支持 `start` / `complete` / `skip`。切换正在执行步骤将旧步退回 pending。完成或跳过当前步清除游标。无活动计划、未知动作和越界报错。复用一次状态变更逻辑供在线执行和 transcript 重放，向 sink 交付导致变化的动作和独立状态副本，释放状态锁后调用。在线结果保持可识别的 `[plan: step N started]`、`[plan: step N complete, …]`、`[plan: step N skipped]`。`PlanAnalyze` 禁止 `plan` 状态变更。
- [ ] Plan 6 接入事件及权限变更。当前会话的有效批准转 `PlanExecute`，seed 新状态并清除旧的 `pre_approved`。批量批准后仅显式成功的 `plan(start)` 开启 Bash/Write/Edit 的按步预批，清除活动步或用户按 Esc 时撤回。Esc 可保留活动步骤，完成或跳过其它步骤以及恢复状态均不得重新开启预批。普通批准仍按当前偏好处理每次调用。调整转 `PlanAnalyze`，保留已有进度并撤回预批。取消提案转 `Workflow::None`，清空步骤、批量批准标志及预批。Plan 7 headless 使用 `Mode::Disabled`。恢复时按下述 transcript 状态选择工作流，保留当前 Preference，清空临时预批及会话审批缓存。
- [ ] 为 `propose` 决定和 `plan` 步骤明确状态应用边界，在提交状态变更时复核取消。应用前收到 turn 取消时不更新状态、不写快照，也不生成决定或步骤成功标记。已经应用的变更必须返回对应结果，后续取消或可选快照的失败只影响剩余操作。Plan 5 用可控回调分别覆盖提案和步骤在应用前后取消。Plan 6 的正常取消收尾仍发出并保留已应用的工具结果，沿用原调用名和 ID，并在 `TurnEnd` 按保存策略提交。用受控取消的 Agent 集成测试分别断言在线的工作流、步骤和游标与结果重放一致。无盘会话保留内存结果。
- [ ] `plan::artifact` 按 Schema §8 以 `Paths::project_plans(canonical_cwd)` 为根写入 `<slug>.md`。文件名取至多五个安全词，空 slug 退回 `plan`，冲突尝试 `-2` 到 `-99`。标题、问题、编号步骤及可选 `why_now` 写入 Markdown 正文。frontmatter 包含 `schema_version: 1`、经 YAML 字符串转义的 `session_id`、UTC epoch 秒 `created_at`、`source: "propose"`。构造权限 0600 的同目录临时文件并完整刷写，私有目录沿用 Schema §1。用同目录硬链接原子排他发布，目标已存在时试下一个后缀，其他失败清理临时名并报告。通过并发和失败注入验证字节及清理。无盘时写入口不建目录。实际快照写失败仅附注并上报，审批与后续步骤继续。
- [ ] 保留 `reconstruct_from_transcript(&[core::types::Message]) -> (Vec<Step>, Option<usize>)`，与恢复工作流入口共用一遍按已提交消息顺序的重放。带工具调用的 assistant 消息开启一个批次，其后连续的 `role="tool"` 消息仅与该批次内非空且唯一的 ID 和同名工具配对。遇到下一条非 tool 消息便关闭旧批次。每次调用至多消费一次结果，拒绝同批歧义 ID 及重复结果，不跨批回找。不同批次可合法复用同一个 ID，有效结果仍按 transcript 顺序处理。测试覆盖复用 ID 的两批均生效、跨批迟到的孤儿结果不起作用，以及同批重复 ID 不改变工作流。
- [ ] 有效 `[plan: approved]` 用已批准步骤替换旧计划并转执行态。已配对但无法验证步骤的批准清空旧步骤和活动游标，恢复决定明确为 `PlanAnalyze`。有效 `[plan: cancelled]` 清空步骤并退出工作流，`[plan: adjust requested]` 保留已有进度并转分析态。首次批准之前也可记录取消或调整。只有有效计划处于执行态时才重放成功的 `plan` 步骤，结果须与有效动作和步骤索引一致。越界和失败步骤跳过。
- [ ] `propose` 批准与 `plan` 成功结果的首行保留既有协议标记，第二行固定为 `[plan: replay v1] ` 加单行 JSON，只记录已批准的 `steps` 或已执行的 `action/index`。第二行以 `[plan: replay` 开头即进入版本及结构校验，未知版本或损坏内容按相应的无效结果处理。只有无重放行的旧式 Rust fixture 使用已配对的 assistant 参数。Plan 5 在 `plan_snapshot.rs` 构造原参数不同于实际调用参数的 `Registry::dispatch` 用例，直接验证重放。Plan 6 验证真实 pre-tool 改写后的结果以原 name/ID 提交且重放行字节保持不变，保留 assistant 原始参数和 Schema §2 布局。Plan 7 用已提交 JSONL 驱动 CLI 重启恢复。
- [ ] 恢复结果区分无工作流记录、执行、分析和显式退出。Plan 7 显式 `-plan` 采用 `PlanAnalyze`，其余情况按已提交 transcript 的恢复决定，无记录时保留启动默认值。旧的临时预批均不恢复。Plan 5 验收覆盖首次批准前调整或取消、取消后重新批准、无法配对的结果，以及已有执行或分析状态后出现已配对的损坏批准。末尾已提交批次有未完成的同批调用时，仅重放仍有效配对的结果，即使启动偏好为 Yolo 也保存分析门禁。修改或删除快照 Markdown 不改变恢复结果。
- [ ] **Plan 7 持久恢复。** 先从原始已提交前缀重放，并按原始末批判定配对，再修复历史。保留已配对的计划调用和结果原文及相对顺序，包括重放后进入分析态的损坏批准。清理未完成的调用和未消费的重复或孤儿结果，不得让原本歧义的 ID 在删除后变为有效配对。修复前后重新重放，工作流、步骤和游标必须一致。若无法安全保留决定或重放不一致，返回诊断并停止续作，不保存修复。普通无计划结果的修复沿用 Plan 2 的 `Session::repair` 契约。持久会话在同一 `SessionWriter` 独占锁内用 `save_atomic` 保存修复，单改 `tool_calls` 也须标记重写，保存成功后才允许追加或继续执行。无盘只在内存修复。用 `tests/cli_plan_resume.rs` 覆盖同批另有未完成调用时的有效批准、调整、取消和损坏批准。后三类先建立旧执行态，确认续作没有误回到旧批准。首次恢复与保存后的第二次恢复必须得到相同决定。对同类 fixture 验证 `--no-save` 恢复计划并保留磁盘原字节。未提交尾段的同类结果不参加重放。

| 上游行为锚点 | Rust 用例 |
|---|---|
| `askuser/{askuser_test,askuser_v2_test}.go` 单选、多选、自由文本、Esc、Disabled、v2 优先及透传 preview | `ask_user::preserves_v1_and_v2_result_shapes`、`ask_user::validates_without_invoking_callback`、`ask_user::disabled_suggests_plain_text` |
| `propose/propose_test.go` 批量/普通批准、调整、取消、Disabled，`dedup_test.go`、`artifact_integration_test.go` | `plan_mode_tools::proposal_drives_four_choices_with_callback_order`、`plan_mode_tools::disabled_keeps_analyze_and_does_not_write`、`plan_mode_tools::approved_artifact_status_is_observational`。Plan 5 分别验证执行态命中同一有效批准和分析态重新询问。Plan 6 集成验收从批准、调整到相同步骤获重新批准的完整工作流。 |
| `plan/plan_test.go` `TestExecute_StartReplacesPreviousInProgress`、`TestSnapshot_IsDefensiveCopy`、各种无效索引/动作 | `plan_mode_tools::step_transitions_emit_defensive_snapshots` |
| `plan/artifact_test.go` `TestWriteArtifact_ConflictAppendsCounter`、`TestWriteArtifact_NoTmpLeftBehindOnSuccess`、slug 测试及 Schema §8 | `plan_snapshot::writes_frontmatter_and_reserves_unique_slug`、`plan_snapshot::publish_failure_preserves_existing_plan`、`plan_snapshot::no_save_leaves_plans_directory_absent` |
| `plan/reconstruct_test.go` `TestReconstruct_MultipleApprovalsKeepLatest`、`TestReconstruct_CorruptedPlanArgsSkipped`、`TestReconstruct_StartReplacesPreviousInProgress`。M2 §B2 与矩阵 `#5` 成功结果校验 | `plan_snapshot::replays_only_successful_paired_calls_after_last_approval`、`plan_snapshot::reconstruction_ignores_markdown_changes`、`plan_snapshot::honors_later_cancel_or_adjust`、`plan_snapshot::pairs_results_only_within_their_assistant_batch`、`plan_snapshot::keeps_paired_decisions_in_a_partial_batch` |

```sh
cargo test -p arbitrate-tools --locked --test ask_user --test plan_mode_tools --test plan_snapshot -- -q
```

#### 任务 B2-S2 `Skill`、`skill_fetch`、`skill_commit`

**文件** `tools/{skill.rs,skillinstall.rs}`、`tests/{skill_tool,skill_install_tools}.rs`，跨层目标准备落在 `arbitrate-state::skillmgr`。沿用现有 `SkillSet`、遥测 writer 和 `skillmgr` 的暂存、提交与获取接口，每个会话持有独立的 `StageStore` 和进行中的阻塞任务。fetch 审批拒绝或取消时零下载和暂存，commit 在审批前只读核验安装目标，拒绝或取消时零安装目录、锁、事务标记或安装写入。回收本次未交付的暂存，进行中的提交需返回实际完成或回滚状态。测试只注入可计数的本地 fetcher。Plan 7 提供生产获取适配器。

- [ ] `Skill` 仅接收 `name`，大小写精确保留对外工具名。已知名称返回完整 body 和来源，未知列出可用名称。注入可选 stats writer 与会话 EnvFn（会话/项目/模型/provider 元数据和时钟）。成功调用尝试追加一行 schema §5.2 遥测。遥测失败不丢失正文。`PlanAnalyze` 仍返回正文，跳过所有遥测。`--no-save` 组装时省略 writer。
- [ ] `skill_fetch` 接受 `source`、可选 `name/subpath/sha256`。以 canonical CWD 解析本地来源。先经 `Kind::SkillInstall` 的暂存效果检查，再允许下载、Git 获取或创建暂存。类型、空输入校验与效果检查先于 IO。摘要使用请求声明名称或可靠的请求标签，明确本次只拉取暂存。输出 `name/description/source/source_type/files/body_preview/stage_id`，`stage_id` 为唯一可引用的私有句柄。固定输出 `StagePreview.source` 的表示，后续提交参数须与其匹配。遵循 schema §5.1，只以 `stage_id` 引用暂存，取消时回收本次未交付的记录。
- [ ] `skill_commit` 接受 `stage_id`、`name`、`source`、`scope`（`user` / `project`）、可选 `force`。先 `peek` 验证会话、名称和预览来源，再准备实际目标并通过 `Kind::SkillInstall` 审批。摘要展示来源、实际目标及覆盖选项。Ask 模式的 `force` 每次按实际目标确认，普通安装会话授权不覆盖强制替换。提交用这一次批准的 scope、`force`、名称、来源和摘要生成 `CommitOptions`。fetch 和 commit 均在阻塞任务真正开始副作用前，再检查批准时的策略代次、工作流和取消。拒绝时目标保持原状，暂存可重试。成功后不可再次提交，结果提示 `/new` 或重启生效。分析态两工具零 IO 和零审批回调。
- [ ] 与 state 同批补齐安装目标绑定。预览从显式基址只读准备目标，记录物理父目录和已有组件身份。提交沿用同一绑定，在创建缺失目录或锁之前重验目标及暂存预览。成功取得安装锁后、恢复或准备事务前，通过同步门控重新检查同一授权代次、取消和目标绑定，发布之前再次复核。锁、事务标记、拷贝、发布、回滚和清理均从绑定的父目录定位。若发布前出错，按现有协议回滚，已原子发布时如实报告已提交及后续告警。Rust fixture 分别覆盖审批期间更换父目录、等安装锁时撤权、发布前更换父目录和发布后取消。等锁用例预置目录与锁，断言释放后零恢复、事务标记和安装写入。保留既有事务协议和上层签名兼容。
- [ ] 从状态错误和清理告警映射到工具结果时，仅保留可安全展示的来源、目标、阶段和原因类别。私有暂存绝对路径不能出现在 fetch/commit 成功结果、失败或清理告警。保留各类错误可辨识性。以注入的暂存或清理故障验收输出，并验证同一 `stage_id` 可按结果语义重试或已被消费。

| 上游行为锚点 | Rust 用例 |
|---|---|
| `skilltool/skilltool_test.go` `TestSkill_ReturnsBodyForKnownName`、`TestSkill_UnknownNameListsAvailable`、统计测试 | `skill_tool::returns_frozen_skill_and_records_only_when_enabled`、`skill_tool::analyze_reads_without_stats_write` |
| `skillinstall/skillinstall_test.go` `TestFetch_ProducesValidMetadata`、`TestCommit_UserScope`、`TestCommit_ProjectScope`、`TestCommit_Denied`、`TestCommit_NameMismatch`。§5.1 私有暂存 | `skill_install_tools::stages_then_commits_approved_exact_preview`、`skill_install_tools::rejects_cross_session_or_changed_stage`、`skill_install_tools::analyze_and_denial_have_no_install_effect` |

`cargo test -p arbitrate-tools --locked --test skill_tool --test skill_install_tools -- -q`

#### 任务 B2-S3 记忆工具接入与写入边界

**文件** `tools/memorytool.rs`、`tests/memory_tools.rs`。注入可选的会话共享 `Arc<state::memory::ProjectMemory>`、确定性时钟及可选观察队列回调，回调只消费 `ExecContext` / `memory::Entry` 等下层类型。五工具均串行调度。可保存会话的记忆加载失败时保留四个显式工具的 schema，调用报告记忆不可用，零新建、审批或入队。由上层记录原始加载诊断并继续启动。

- [ ] `memory_recall` 只接受 `name` 或 `query` 其中之一。按名取得原条目和完整正文，常规可保存态经非交互记账效果门禁后自动调用 `touch_recall`，由 state 处理计数与第三次自动晋升。效果门禁关闭时仍可读取原条目，记账失败时交付条目及提示。按名可以取得陈旧条目，查询只取 `!Entry::is_stale()` 的条目，按大小写无关的 tagline/tags 子串匹配并返回名称、tagline 和 tags。查询不触碰计数。保留上游按名返回触碰前的条目视图，并在测试中从实际重载状态断言计数。分析态 `Allow` 且 `get/entries` 之后直接返回，零 touch、晋升和文件写。
- [ ] `memory_remember` 接受 `name/tagline/content/tags` 并在获准后将新的手工条目传给 `ProjectMemory::add`。同名覆盖保留既有 `created_at`，按 state 写入新的 `updated_at`，其余内容及来源和计数依新手工条目语义。`memory_amend` 接受 `name/append_content`，修剪并拒绝空白内容，委托 `amend` 加入时间分隔。`memory_archive` 要求 `name` 和修剪后非空的 `reason`，委托 `archive`。找不到条目时返回模型可读结果。三类显式写效果使用 `Kind::MemoryRemember` 并填充 `Display.memory_name`，分析态一律拒绝。已启用保存的常规态或执行态允许自动 recall 记账和 observe 入队，均独立于 Permission Preference。测试在 Ask 和 Deny 分别验证相同的自动效果、零审批，再对照分析态和无盘会话。
- [ ] `memory_observe` 校验与 remember 同形态的候选，经非交互效果门禁后仅调用注入的 enqueue，成功返回空串。Plan 6 负责异步过滤、去重、接收上限、可见结果占位 `"(no output)"` 与落盘。队列在实际落盘前重新判断当前保存态和工作流，分析态丢弃尚未开始写入的候选。Plan 6 用已入队后切换分析态的屏障测试证明没有自动写入。组装时需要已加载的项目记忆、DeepSeek 专属车道、`SEEK_AUTO_DISTILL` 启用及有效队列。`SEEK_AUTO_DISTILL` 默认开启。`--no-save` 下整组裁剪，已有数据只供 Plan 6 构建只读提示。
- [ ] Rust 临时目录先建立 auto-sourced 条目和既有文件快照。验证分析态 recall 点名与查询成功、整个目录树字节相等、其余四工具不落盘且零观察入队。常规态走 `Registry` 调度，精确断言回答、计数晋升/归档及重启重载。混合真实串行/只读并发流由 Plan 6 继续验收。

| 上游行为锚点 | Rust 用例 |
|---|---|
| `memorytool/memorytool_test.go` `TestRecall_HitReturnsEntryAndBumpsRecall`、`TestRecall_RejectsExtraFields`、`TestRemember_AskDeniedSkipsWrite`、`TestRemember_RoundTrip_PersistsAcrossReload` | `memory_tools::recall_query_and_touch_are_distinct_effects`、`memory_tools::remembers_only_after_gate_and_reloads` |
| `memorytool/{amend,archive,observe}.go` 与 D11 / B2 | `memory_tools::writes_and_observe_share_effect_policy`、`memory_tools::analyze_allows_recall_with_zero_metadata_change`。上游 `TestRecall_ReadOnlyInterface` 由 Rust 串行分类断言替代 |

`cargo test -p arbitrate-tools --locked --test memory_tools -- -q`

#### 跨计划核对

- `think` 的现行 B2 行把 `deepseek-flash` 写作调用模型。上游 `think.go::modelName` / `TestThink_UsesCurrentModel` 和 `cmd/seek/main.go:1558-1559` 实际在每次调用中读取会话模型，Flash 是缺省值。实现采用实时模型，与权威 B2 同批核对和修订。
- Go `plan/artifact.go` 的日期前缀和 Markdown 元信息已由 schema §8 的 `<slug>.md` / YAML frontmatter 替换。Go `plan/reconstruct.go` 使用最后批准及调用关联重放，Rust 按有效结果恢复工作流，并从工具结果保留重放所需的实际参数。续接后的新预批需要当前交互授权。Go `propose` 比较历史最后批准的步骤，Rust 把去重限于当前执行态的有效批准，使调整后可再次确认相同步骤。
- Go `skillinstall` 的公开暂存路径、`memorytool.Recall.ReadOnly()` 与工具前置效果检查服从本项目 Schema §5、D11 与 B2。这些偏差由 Plan 5 的 stage 绑定、串行元数据及零写盘测试覆盖。
- B2 将技能拉取与提交都归 `Kind::SkillInstall`。沿用 `ApprovalRequest` DTO，在策略层区分暂存与安装两种效果。暂存审批使用来源和可用的名称，`AllowKindForSession` 至多许可本次暂存，暂存不会读取或设置安装的会话授权。只有安装审批可授予安装的会话授权。测试覆盖暂存获批后安装被拒、原有安装会话授权不能静默放过后续暂存，以及覆盖标志出现在安装审批摘要。注册、禁用开关、`--no-save` 与工作流验收分别纳入工具组装、Plan 6 及 Plan 7 的测试入口。

## B3 MCP 配置、stdio 客户端与动态工具桥

B3 可与 B2 并行。独立测试向 Plan 4 的 `Registry` 预置静态替身，最终组合验收使用实际 B2 注册表。上游静态参考锁定 `cb27b90d2979f5f840526100b28ade586d034df9`，以 `internal/mcpconfig`、`pkg/mcp`、`internal/tools/mcptool`、`cmd/seek/main.go:1588–1616,4093–4118` 和 `docs/prd/feature-mcp-client.md` §3–4 的源文件及同包测试为行为锚点。项目级信任、M4 保留名和确定性排序遵循 M2 B3、Schema §6 和测试矩阵 #10。

### B3.1 配置读取与授权交接

- [ ] 在 `crates/arbitrate-tools/src/mcpconfig.rs` 定义 `Config`、`ServerEntry` 和按来源保留的装配结果。外部字段为
  `mcpServers`、`mcp_prompt` 和每项 `command`、`args`、`env`、`prefix`、`hint`。`prefix`、`mcp_prompt` 缺省为开启，仅显式 `false` 关闭。保留
  `Option<bool>` 以区分未设置，缺省参数、环境和提示为空。消费兼容配置中的额外 JSON 字段。缺失或空白 `command` 为该项独立诊断且零启动，保留同源其余项。
- [ ] `load_user(paths)` 从 `Paths::mcp_config()` 读取。项目入口 `load_project(canonical_cwd, authorize)` 使用
  `core::paths::project_mcp_json`，复用启动层已规范化一次的物理路径。读取普通文件并执行有限字节上限。文件缺失返回空结果，非普通文件、超限、读取或 JSON 类型/语法错误附带来源、路径和阶段。分别收集两层的诊断，任一层出错后仍可使用另一层。
- [ ] 项目入口一次完整读取到私有缓冲区，对其计算完整 SHA-256 小写 hex。注入的 `authorize`
  仅接收规范化项目路径、配置路径与摘要，返回当前摘要已授权或跳过。拒绝、查询失败、未知版本或哈希不匹配时，项目配置既不解析也不进入桥接。授权后只从原缓冲区解析，把解析结果直接交给启动层。调用方隔离信任库查询、TTY 交互及持久化，工具
  crate 只负责读配置、算摘要与消费判定。授权装配结果同时携带经核对的配置和规范化项目路径，启动层直接以该路径作为 CWD。
- [ ] 认可后合并两个配置来源。r1 采用用户级同名 server 整项优先，跳过项目同名项并输出诊断。有效 `mcp_prompt`
  取用户级显式值、已授权项目显式值、默认 `true` 的第一个可用值。上游只有用户文件，双来源优先级属于 Rust 新决策。在 Plan 5 实现时同步登记 M2 B3 并锁定测试。
- [ ] 测试时经注入的授权回调替换磁盘上文件 A 为 B，断言此次只按 A 的摘要和内容装配，下次读取 B 才重新要求授权。拒绝、空信任库、仅 hooks
  域授权和摘要变化四种情形均断言项目连接次数为零，用户连接仍发生。额外验证缺失无诊断、损坏或超限有诊断、非普通文件不等待流式输入、合法空配置、两个布尔默认值及缺 command 的单项降级。
- [ ] `arbitrate-tools` 用已锁定的 workspace `sha2` 计算摘要。当前 Rust 仅有 `Paths::trusted_projects_json()` 路径入口和 Schema §6
  规格，`arbitrate-agent` 尚无 `hooksconfig::TrustStore`。Plan 5 的测试用摘要感知回调替身，实际信任库位于 Plan 6。

### B3.2 MCP stdio 生命周期

- [ ] 新建 `crates/arbitrate-tools/src/mcp/mod.rs`、`client.rs` 和 `types.rs`。提供
  `Client::start_server`、可注入异步流的构造入口，以及 `initialize`、`list_tools`、`call_tool`、`close`。工具调用通过 `ExecContext::cancel()`
  传入已有 `CancelSignal`，启动发现同样可使用取消信号。请求方法接收有限时长或 deadline，测试注入短时长，避免依赖实际等待固定秒数。
- [ ] 在调用 `tokio::process::Command` 前解析出明确的程序路径。含目录的相对命令基于授权装配结果的项目 CWD 解析，子进程 CWD 同样使用该目录。裸命令按宿主预先提供的绝对 PATH 目录查找，排除空项、相对项及隐式当前目录搜索。解析完成后直接传递可执行文件和 argv。Windows 将盘符相对和无盘符根路径，以及需要由 `cmd.exe` 隐式执行的批处理包装器，作为单服务诊断处理。stdin/stdout 接管为独立协议管道，stderr 丢弃或独立消费。先 `env_clear()`，再用
  `core::childenv::sanitized(&[])` 设置继承项，最后应用 server 明示 `env`。用 `split_once('=')` 保留值中后续等号。合成环境测试覆盖宿主凭据和 `SEEK_*`
  不隐式继承、明示环境覆盖同名值。
- [ ] 发出逐行 JSON-RPC 2.0，递增非零数字 ID，`initialize` 使用版本 `2024-11-05`、空 capabilities、产品客户端标识 `arbitrate` 与当前包版本。握手成功后发送无 ID 的
  `notifications/initialized`，再发 `tools/list`（参数 `{}`）。仅支持 `2024-11-05`，协商结果若为其他版本，报告握手失败并回收连接。若对端返回非空 `nextCursor`，报告需要分页并回收该服务。`tools/call` 参数包含原始工具名和 JSON 对象 `arguments`，省略参数时发送 `{}`。
- [ ] 单所有者串行写入完整帧，独立读取端按 ID 分派给等待者。先区分带 `method` 的入站消息，实际响应才参与按 ID 分派。忽略无从匹配或迟到的响应。每次调用的期限涵盖排队、写入和响应。取消、超时或丢弃调用 future 均释放等待槽和未写出请求的队列配额。开始写入前再次判定取消和期限。半帧写入失败或超过期限且无法确认帧完整时关闭连接。读端在解析前实施逐帧字节上限。待写队列同时限制请求数和总字节数，待响应槽限制并发数。Rust fixture 覆盖超限和背压，包括对端停读、丢弃 future、带 `method` 的消息与响应交错。坏响应、EOF、子进程提前退出或关闭将等待者唤醒并返回有阶段的错误。RPC 错误保留错误码和消息。
- [ ] 正常关闭先停止收新请求、释放 stdin，让对端在有限宽限内退出，超时 kill + wait，回收读写任务。重复 `close`
  等待同一次关闭结果。关闭任务持有子进程和读写任务，主动唤醒读写任务结束，无需等待对端关闭全部管道。单个等待者被取消时仍完成回收。连接所有者释放时请求同一清理流程。握手/发现失败、零工具或无工具可注册的服务走同一回收路径。已完整写出的调用取消只结束本地等待，对端可能继续执行。传输完整时，单次调用超时后可继续发起其它调用。真实进程验证回收。
- [ ] 本任务在 `arbitrate-tools` 的现有 `serde_json` 依赖上启用 `raw_value`，以支持独立 crate 的定向测试。`ToolDef` 缺省 description 为空串，缺失 schema 只诊断该工具。用该 feature 在响应 `result` 和 `inputSchema` 边界保留发现时的原始 schema，供桥接和提示生成。属性顺序用 raw duplex fixture 验证，`mcp-mock` 负责实际传输与乱序工具列表。注册表仍按既有 `Value` 解析一次并输出 wire schema。

锁定上游以互斥锁串行请求，阻塞读取仅在帧间检查取消。Rust 的请求分派和回收按 M2 B3
支持进行中的取消、超时和并发，保留上游按 ID 匹配与忽略无关响应的行为。测试用合成对端分别
制造响应重排及停滞，验证彼此独立的调用结果。

### B3.3 发现、命名、执行与提示

- [ ] 新建 `crates/arbitrate-tools/src/mcptool/mod.rs`、`bridge.rs`、`prompt.rs`，并在本任务增加只读的 `Registry::is_frozen()`，供 B3 定向测试和 I1 共用。`load_servers` 接收已解析且经过来源门控的配置、待组装注册表和取消/超时参数，并留可注入的异步 `connect_fn`。拒绝已冻结的注册表，探测次数为零。按配置 server 名排序连接，完成握手与发现后按原始工具名排序分配注册名。每个 server 的握手和发现有有限预算，单服务失败保留诊断并继续。会话取消或丢弃发现任务时停止后续启动，回收前面和当前已启动的连接。取消的组装不发布部分注册表。返回成功注册的提示元数据、每项诊断与持有连接的会话关闭句柄。
- [ ] 所有适用的静态工具先注册。默认名为 `<server>__<tool>`。显式 `prefix=false` 能使用空闲裸名。已实际注册的名字和四个 M4 保留名
  `agent`、`enter_worktree`、`exit_worktree`、`schedule_wakeup` 一律对裸名视为占用，碰撞回退前缀。回退名仍重名时由注册表检测，记录诊断并跳过该项。对单个 server
  重复宣告同一个原始名、空名或非对象 schema 给出诊断。在同名重复声明间拒绝选择胜者，避免宣告顺序决定模型可见 schema。
- [ ] `Bridge` 实现既有 `Tool` trait，记录原始名、注册名、配置 server 名、描述和 schema。沿用 `Registry::register` / `dispatch` /
  `dispatch_stream`，默认非只读、非流式、`PlanAnalyze` 拒绝。即使 server 自报只读，分析态 dispatch 也产生零 `tools/call`。解析 args 为对象后才发送 RPC，保留
  server 自有参数键。畸形输入转换 `ToolError::InvalidArgs`。取消转换 `ToolError::Cancelled`，其他通讯错误及 `isError: true` 转
  `ToolError::Execution`，错误包含注册名及适用的 server 消息。
- [ ] 结果按原相对顺序取非空 text 块，以换行拼接，忽略非 text 块。成功但无文本返回 `mcptool <name>: (empty response)`。测试通过注册名 dispatch，但 `mcp-mock`
  或替身按原始 tool 名收到调用。验证坏参数、分析态或调用前取消时都未发送请求。
- [ ] `prompt_section` 仅消费注册成功的 server/tool 元数据，server 按配置名、组内 tool 按注册名排序。稳定复用上游 section
  标题、分段与换行。每组显示实际注册名及参数签名，必填参数裸写、其余加 `?`。properties 的键顺序用局部 serde map visitor 从原始 schema 提取，缺失或不可用时渲染 `tool()`，不启用
  workspace 禁止的 `serde_json/preserve_order`。
- [ ] 每组提示顺序为有效配置 `hint`、`known_servers`（初始只含 `semble`）、通用工具清单。按锁定源码处理 hint
  两端空白、缩进行和空行，保留正文文字。通用段从排序后首个非空描述中提取首句并归一为单行。无注册工具或有效 `mcp_prompt=false` 时返回空字符串，工具照常注册。使用反序工具列表锁定提示与 schema 冻结的输出。上游的服务内
  discovery 顺序改为 M2 确定顺序，参数文档顺序仍保留。Rust 的 Semble fixture 按注册名排序工具清单，保留上游标题和正文。
- [ ] Plan 7 顺序为注册适用 B2 工具 → 读取/授权 MCP 配置 → 发现并注册 → 生成一次 MCPSection → 校验并应用 `-tools` → 首次
  `Registry::wire()`。沿用上游语义，提示描述成功发现和注册的工具，最终白名单决定当次请求允许调用的工具。注册表首次 `wire()` 后缓存固定，全部注册和白名单裁剪必须在此之前完成。会话内复用冻结结果。

### B3.4 测试落点、验收命令与后续阶段

| 上游锚点或 Rust 规格 | Rust 测试落点与断言 |
|---|---|
| `internal/mcpconfig/config_test.go` 的 `TestLoadFrom_{Missing,Valid,InvalidJSON,PrefixField,HintField}`、`TestPromptEnabled` | `tests/mcpconfig.rs` 中 `user_file_keys_defaults_and_errors` 使用临时配置，覆盖默认前缀、前缀关闭、hint 与两种显式 prompt 值。 |
| Schema §6、M2 B3、项目移动矩阵 | `tests/registry_mcp.rs` 中 `untrusted_project_never_connects_but_user_server_connects`、`approval_uses_the_same_bytes_after_file_changes`。`tests/mcpconfig.rs` 中 `approved_configs_merge_without_replacing_user_servers` 锁定本计划的双来源规则。 |
| `pkg/mcp/client_test.go` 的 `TestClient_{Initialize,ListTools,CallTool,CallTool_NilArgs,ContextCancelled}` | `tests/mcp_client.rs` 中 `initialize_notifies_before_discovery`、`call_without_arguments_sends_object`、`cancel_before_sending_writes_no_request`，使用 `tokio::io::duplex` 记录请求，断言版本、通知无 ID 和方法顺序。 |
| `TestClient_{Concurrent,RPCError,MalformedResponse,TextContent_MultiBlock,TextContent_Empty}` 及 B3 取消/超时强化 | 同文件验证乱序 ID 分派、停滞请求取消/超时之后继续调用、传输终止清空等待者、RPC 错误和文本输出、帧与队列上限、协商版本不符、分页响应和回收。 |
| `internal/tools/mcptool/bridge_test.go` 的 `TestLoadServers_{PrefixPolicy,DeterministicRoster,Empty}`，PRD D1，测试矩阵 #10 | tools crate 的 `tests/registry_mcp.rs` 中 `discovery_orders_servers_and_continues_after_failure`、`no_prefix_respects_static_reserved_and_discovered_names`、`failed_or_empty_server_is_closed`、`irreconcilable_names_are_diagnosed`。断言四个保留裸名均不占用，已注册重名回退，多个服务独立回收且空发现不产生提示。 |
| B3 整体发现取消 | 同文件让 A 完成发现、B 停在握手，再分别触发会话取消及丢弃组装 future。断言 A/B 均回收，C 零连接，宿主无部分注册表。用所有权或暂存注册隔离尚未完成的结果。 |
| `TestBridge_Execute_{HappyPath,BadJSON,IsError,EmptyResponse,ContextCancelled}`、`TestBridge_NameDescriptionSchema` | 同文件 `registry_dispatch_uses_original_tool_name_and_maps_results`、`plan_analyze_rejects_mcp_before_wire_call`，检查成功/空输出、参数失败、工具错误、取消和分析态零 RPC。 |
| `internal/tools/mcptool/prompt_test.go` 的 `TestPromptSection_{GoldenSemble,Empty,Deterministic,Tier1HintWins,Tier3Fallback,Tier3NoDescription}`、`TestSignature_ParamOrderAndMalformed`、PRD D2–D3 | 同文件 `prompt_tiers_and_schema_document_order`、`prompt_disabled_and_empty_section_have_zero_bytes`、`reordered_discovery_freezes_same_wire_and_prompt_bytes`。冻结后重复 dispatch 并比较 wire 与提示原始字节。 |
| `src/bin/mcp-mock.rs` 和测试矩阵 #10 | 根包 `tests/mcp_client_stdio.rs` 中 `scripted_discovery_and_dispatch_use_real_stdio`、`stalled_server_is_killed_and_reaped`，复用 Rust mock 的 `match_method`/`match_tool`/`stall`。反转两份 `tools/list` 脚本测试跨真实启动冻结字节。保留 `mcp_mock_selftest` 的坏 JSON `-32700` 后恢复等 fixture 断言。 |
| M2 直接启动契约、锁定 Rust 1.90 的 `std::process::Command` 平台说明 | 根包同文件用真实 mock 验证显式相对程序、获准配置对应的 CWD 和 argv。Windows 原生用例验证含歧义的路径形式或批处理包装器产生诊断且零启动，绝对路径的原生 mock 仍可完成握手。用宿主 PATH fixture 覆盖裸命令的解析边界。 |

真实进程用例和流级用例共享协议期望。前者证明产品客户端经过真实 stdin/stdout 发现和调度，
后者控制时序并观察在途请求。真实进程的停滞用例同时验证超时触发和关停路径，需要观察进程已回收。

表中省略 crate 前缀的测试文件均位于 `crates/arbitrate-tools/`，根包测试另有标注。`CARGO_BIN_EXE_mcp-mock` 由根包集成测试提供。为根包的真实 stdio 集成测试加入 workspace 的 `arbitrate-tools` 和 `tokio` 开发依赖并更新锁文件。tools crate 内测试依赖现有 Tokio，不在测试中嵌套运行 Cargo。运行顺序如下。

```sh
cargo test -p arbitrate-tools --locked --test mcpconfig -- -q
cargo test -p arbitrate-tools --locked --test mcp_client -- -q
cargo test -p arbitrate-tools --locked --test registry_mcp -- -q
cargo test -p arbitrate --locked --test mcp_client_stdio --test mcp_mock_selftest -- -q
cargo test -p arbitrate --locked --test dependency_graph -- -q
```

- [ ] **Plan 6** 实现 Schema §6 的 `hooksconfig::TrustStore`，按 `mcp:<canonical_project_path>` 查询并校验
  scope、路径和完整内容摘要。将损坏或未知版本降级为空信任库并报告，常规读取和 `--no-save` 查询不创建、修复或写入磁盘。`sysprompt::compose` 固定位置消费一次
  MCPSection，空串保持系统提示原字节。
- [ ] **Plan 7** 结合启动模式接上信任回调。已授权可在非 TTY 和 `--no-save` 使用。缺授权或摘要变更时，管道、重定向、`-json` 和 `--no-save` 跳过项目配置并告警到
  stderr。允许显式审批的 TTY 文本入口（含 `-p`）提交同一份摘要，批准后仅装配已读取的配置字节，拒绝或持久化失败则跳过。stdin 没有 TTY 时不消费管道输入。
- [ ] **Plan 7** 用真实 CLI 覆盖四个保留名逐项 `-tools` exit 2、匹配授权时 mock 确实收到握手与发现请求、非 TTY 未获授权零项目进程启动、`--no-save`
  已有授权仍连接且三处文件树不变化（矩阵 #2）、二轮模型请求工具 schema 与 MCPSection 字节恒定。进程和临时配置均使用 Rust fixture。

## 集成任务 I1 · 组装并冻结会话工具集

**涉及文件** `crates/arbitrate-tools/src/{lib.rs,registry.rs,tools/mod.rs}` 与 `crates/arbitrate-tools/tests/{registry_mcp.rs,registry_tools.rs}`。B3 负责 `registry_mcp.rs` 的协议桥测试，I1 补充组装用例。

- [ ] 先随各模块任务合入对应声明和测试可用的构造入口。各任务使用现有 `Registry` 单独验证公开派发，完整会话组装在模块齐备后执行。
- [ ] 写失败测试。全功能夹具应有 24 个静态工具，逐个断言名称、只读/流式属性和可解析的 schema 对象。构造不同的注册顺序与 MCP 发现顺序，验证最终 `wire()` 按工具名排序且序列化字节一致。在分析态用更换后的最终参数驱动已注册工具，验证拒绝时零工具效果、零流式增量。
- [ ] 在 `arbitrate_tools::tools` 提供会话组装入口。外层传入模型车道、模式、保存策略和已经构造的依赖；组装入口按显式选项注册工具。共享本会话的 `fsobserve::Store`、`bgjob::Manager`、`lspclient::Manager` 和单个 `RepeatGuard`。复用 `with_repeat_guard` 包装上游选中的 `read`、`grep`、`list_dir`、`bash`、`git`、`webfetch`、`web_search`，验证包装保留权限、流式和错误类型判定。
- [ ] 完成静态注册之后，加入经过信任门控的 MCP 工具及其会话提示段，再验证并应用请求的工具白名单，最后调用 `wire()` 冻结。按上游保留从已加载工具生成的会话 MCP 提示，最终可调用集合以裁剪后的注册表为准。向上层交付工具表、提示段、启动警告和连接所有权，供调用方统一收尾。组装失败时归还或回收已启动的连接。
- [ ] 白名单按逗号拆分、去空白、丢弃空项并去重。空输入保留工具集。全部名称有效时复用 `Registry::whitelist`。未知名错误携带未知项和可用名称。同一批次中任一未知名均保持注册表原状。保留 Plan 4 的 `Registry` mutator 行为。新增组装入口复用 B3.3 的冻结查询，在任何修改前拒绝已冻结的注册表，并在成功组装后封装表的独占所有权，向宿主仅提供共享引用与受控派发。冻结后比较 `names`、`dispatch` 与 `wire()` 的工具名集合及跨轮 schema 字节。实际 stderr、exit 2、会话记录工具集与续作提示由 Plan 7 接线。
- [ ] 验证观测存储、暂存记录、作业、LSP、MCP 连接和 RepeatGuard 按会话隔离。默认 MCP 前缀、自报的只读属性、工具名恰好与内置工具相同等情形都须经过优先级和权限测试。经 `assert_no_tool_streams_and_is_read_only` 核验全表。

| 注册条件 | 工具 |
| --- | --- |
| 基础 15 项 | `read`、`grep`、`list_dir`、`write`、`edit`、`bash`、`git`、`ask_user`、`monitor`、`propose`、`plan`、`references`、`Skill`、`skill_fetch`、`skill_commit` |
| 默认启用，`SEEK_NO_WEBFETCH` 可关闭 | `webfetch` |
| DeepSeek 车道，`SEEK_NO_WEBSEARCH` 单独控制搜索 | `web_search`、`fim_complete`、`think` |
| 可保存会话的 5 项记忆工具，其中 `memory_observe` 还需已加载项目记忆、DeepSeek 车道、启用 `SEEK_AUTO_DISTILL`（默认开）与注入的观察入口 | `memory_recall`、`memory_remember`、`memory_amend`、`memory_archive`、`memory_observe` |

四个 M4 保留裸名 `agent`、`enter_worktree`、`exit_worktree`、`schedule_wakeup` 在静态集合中不存在。MCP 无前缀命中时用服务名前缀，白名单中的保留裸名一律按未知名处理。

| 本地上游行为锚点 | Rust 验收目标 |
| --- | --- |
| `cmd/seek/main.go:1485–1516,1543–1568,1617–1639,2079–2082,2119–2130` 与 `internal/tools/streaming_invariant_test.go` | `registry_tools.rs` 的 `all_builtin_schemas_and_meta`、`tool_availability_by_lane_and_session_mode` 与 `repeat_guard_preserves_effect_and_streaming_metadata` |
| `cmd/seek/main.go:1570–1614,2150–2162` 与 `cmd/seek/tools_flag_test.go` 的 `TestApplyToolsWhitelist_FiltersAndRecords`、`TestApplyToolsWhitelist_EmptyKeepsFullRegistry`、`TestApplyToolsWhitelist_UnknownNameErrToolsUsage` | `registry_mcp.rs` 的 `load_then_filter_then_freeze`、`schema_bytes_stable_across_discovery_order`、`unknown_whitelist_is_all_or_nothing`；Plan 7 验证 CLI 输出、退出码与会话 metadata |

~~~sh
cargo test -p arbitrate-tools --locked --test registry_tools --test registry_mcp -- -q
~~~

## 集成任务 I2 · 批 B 验收与后续交接

- [ ] 核销本计划的上游行为映射，记录实际 Rust 用例名。现有规格覆盖不了的偏差写明原因与负责阶段。在同一实现 PR 回写对应权威文档，至少包括 M2 B2 的递归查询权限、实时 think 模型和单工具目录计数（17），以及 B3 双来源配置优先级。保持 Schema §6/§8 的兼容布局。
- [ ] 校验矩阵 `#4` 快照适配的失败路径、`#5` 快照发布与 transcript 重建、`#9` 受控派发与零启动、`#10` 注册/裁剪/MCP 冻结。按 `#2` 分清工具层可验证的零自动写入与 Plan 7 的三目录、真实 CLI 联动验收。
- [ ] 核对冻结资产、M2.0 契约以及新引入的依赖边。运行下列门禁，记录实际平台和结果。若 macOS 已知后台作业空输出重现，保留首次失败证据并单独核对失败用例。
- [ ] 将通过 Linux、macOS、Windows 原生 CI 的实现 SHA、原生 job 结果及本计划覆盖记录写入 Plan 5 归档，按迁移索引 §5 更新对应子计划行。Windows 交叉检查单独记录。待 Plan 5 签收后，批 B 结果交给 Plan 6。[迁移进度约定](../../MIGRATION.md)

~~~sh
cargo fmt --check --all
git diff --check
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-tools --all-targets --locked -- -D warnings
cargo test --workspace --locked -- -q
cargo test --locked --test dependency_graph --all-features -- -q
cargo test -p arbitrate-tools --locked --test contracts -- -q
~~~

## Plan 5 实施覆盖

Rust 测试从锁定的本地 Seek 源码及同包测试提取行为锚点，并用本项目的契约决定期望值。下表记录实际测试落点。

| 交付项 | Rust 覆盖 |
| --- | --- |
| F0–F2 文件和检查点 | `file_reads.rs` 的 `read_only_backs_complete_visible_text`、`invalid_text_and_output_elision_do_not_create_complete_observations`、`recursive_analysis_skips_links_and_rejects_external_roots`。 `file_writes.rs` 的读写联动、NFC、LCS 预算和越界预览用例，结合 `snapshotter.rs` 的锁等待、撤销/重做和存储故障路径。 |
| P1 进程所有权和观测 | `shell_jobs.rs` 的 argv、受信 CWD、头尾预算、前台取消回收、后台独立和 monitor 权限。 `bgjob` 库单测及集成测试验证启动与回收边界。产品入口 trampoline 随 Plan 7 验收。 |
| P2 Git 和语义引用 | `git_tool.rs` 的最终 argv、真实仓库只读查询及拒绝外部效果。 `references_tool.rs` 覆盖 UTF-16 坐标、受信进程、长 URI、片段及取消。Git 子进程依据稳定的仓库布局执行，外部进程并发替换元数据路径仍需隔离。 |
| N1–N2 网络读取和 DeepSeek | `webfetch.rs` 和 `webfetch` 库单测覆盖地址、端口、逐跳解析绑定、响应预算与取消。 `deepseek_tools.rs` 覆盖费用、实际请求与流式输出、FIM 补全接真实编辑。 |
| S1 交互、计划和重放 | `ask_user.rs`、`plan_mode_tools.rs` 和 `plan_snapshot.rs` 覆盖 picker、应用后取消、调整后重新审批、快照及已提交决定重放。Agent 取消收尾和持久恢复分别由 Plan 6 与 Plan 7 接线。 |
| S2–S3 技能和记忆 | `skill_tool.rs`、`skill_install_tools.rs`、`memory_tools.rs` 及状态层 `skillmgr` 测试覆盖统计、暂存会话、授权后的实际目标、锁内重验和记忆效果。 |
| B3 配置授权和协议桥 | `mcpconfig.rs` 的 `project_authorizes_buffer_before_parsing_and_rechecks_changed_bytes` 与 `registry_mcp.rs` 的 `untrusted_project_never_connects_but_user_server_connects`、`approval_uses_the_same_bytes_after_file_changes` 覆盖授权与配置缓冲区。`mcp_client.rs` 覆盖协议与请求生命周期。`registry_mcp.rs` 的 `no_prefix_respects_static_reserved_and_discovered_names`、`registry_dispatch_uses_original_tool_name_and_maps_results`、`interrupted_discovery_closes_every_connected_service_without_registering` 覆盖命名、派发和取消清理。 |
| I1 会话组装 | `registry_tools.rs` 的 `all_builtin_schemas_and_meta`、`tool_availability_by_lane_and_session_mode`、`no_save_keeps_explicit_tools_without_automatic_state_writes`、`repeat_guard_and_observation_are_per_session`、`whitelist_validation_preserves_registry_on_error_and_freezes_only_on_success` 覆盖注册、隔离与白名单。根包 `mcp_client_stdio.rs` 的 `session_preserves_discovery_prompt_and_freezes_whitelisted_registry` 跨两次真实启动反转发现顺序，核对提示与 schema 字节、派发和关闭。Plan 6 验收持久信任库和提示组装，Plan 7 验收真实 CLI 启动与续作。 |

Linux 与 macOS 的技能安装通过已打开的父目录执行目录创建、锁定、事务标记、拷贝、发布、回滚和清理。命名空间复核在首次写入和发布前发现路径变化。若父目录在复核后被移动，句柄相对操作仍作用于已获批准的目录对象。句柄测试覆盖已批准目录被改名后，回滚和清理不会触及替换目录。Windows 继续持有禁删除共享的目录句柄，并复用状态层的文件身份查询。
