# M5 Plan 2 — 键位命令、stdio RPC 与只读资产方法

> M5.1 批 A，Wave 1。交付可直接使用的 `arbitrate keys`、`arbitrate -rpc`，以及可由宿主注册的 5 族 12 项只读方法。仅依赖已合入的 Plan 1。Plan 2、3、4、5 可以同时开工，任意顺序合入。

## 1. 基线、范围与并行约定

- **Rust 基线**　`main @ 38a542a`（PR #36，Plan 1 实现 `ce557c5`）。按 [M5 拆分 §2、§3.1 D、§7](../../plans/m5-surfaces.md)、[总纲全局契约](../../seek-rust-rewrite-plan.md#重写与评审边界)、[技术决策](../../DECISIONS.md) D01/D03/D04/D05/D10/D12/D18/D19、[CLI 审计](../../cli-source-audit.md) J3/J15 和 [Rust 存储规范](../../m2-state-schema.md) §2、§3、§6、§7、§9 执行。Plan 1 的 [RPC 公共接口](../../../crates/arbitrate-surfaces/src/rpc/mod.rs)、[分发入口](../../../src/cli/mod.rs) 和 [退出码通道](../../../src/cli/subcommands/mod.rs) 已存在。
- **本地参照**　按 `UPSTREAM-REFERENCE.local.txt` 优先、[仓库记录](../../../UPSTREAM-REFERENCE.txt) 兜底定位本机 Seek。先确认锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 及下列文件可读。缺仓库、缺版本或无法核实文件时停止，请开发者补齐。下文 Go 路径均相对该提交，仅静态查阅。证据取自源码、同包测试和设计，禁止引入或运行 Go、生成对照输出或把本地 Seek 变成构建和测试依赖。
- **数据与依赖**　仅处理 Rust 创建的 `~/.arbitrate`、项目 `.arbitrate` 与显式覆盖路径。沿用 `SEEK_HOME`、`SEEK_SESSIONS_DIR`，不发现、读取或兼容旧项目数据、配置。命令与诊断使用 `arbitrate`。保留 [冻结页面](../../../assets/webfrontend.html)、LICENSE、NOTICE 原始字节。复用 Plan 1 依赖和固定工具链，不改清单、锁文件、feature 或 [依赖图](../../../tests/dependency_graph.rs)，不引入 C-sys、`serde_json/preserve_order` 或 surfaces 与 TUI 之间的依赖。

### 1.1 文件归属与交接

| 位置 | Plan 2 修改范围 | 并行与验收责任 |
| --- | --- | --- |
| `crates/arbitrate-surfaces/src/rpc/` | 增加 `stdio.rs`、资产请求处理与 `methods/{mod,session,memory,project,hooks,stats}.rs`，在现有 `rpc/mod.rs` 导出 | `src/lib.rs` 已导出 rpc。Plan 3 管 ACP，Plan 5 管 controlplane，均无需引用本计划新增类型 |
| `src/cli/subcommands/keys.rs`、`src/cli/rpc.rs` | 独占新文件。共享 `subcommands/mod.rs` 只加 keys 注册，`help.rs` 只清理 keys 的 planned 标记 | 保留 serve 给 Plan 7。Plan 2 不接其他入口的实现或替身 |
| `src/cli/{mod,headless}.rs` | 只接 keys、RPC 的入口、优先级与生命周期。公共初始化继续复用，协议细节下沉到专属文件 | Plan 3 接 ACP，Plan 4 接 Dream/Benchmark。优先级以 §2 T6 为准，禁止依赖兄弟分支新增的枚举、辅助函数或测试文件 |
| 测试与存储 | 新增独立测试目标。共享 `tests/cli_scaffold.rs` 只迁移胜出入口为 keys、RPC 的占位断言。`tests/cli_contract.rs` 追加真实命令校验。state 仅扩展项目只读枚举，agent 仅增加审计浏览读取入口及 T5 的可选提交策略（`session.rs`、`agent.rs`，默认关闭，CLI 只为 RPC 启用） | 不改 Plan 4 的 soul/dream 逻辑、公共测试设施或其他计划的占位预期。合入时对照目标分支重新核查组合分发 |
| 下游 | 交付 `Registry` 注册函数与单条请求处理函数，用 Rust 直接调用验证 | Plan 6 在 Plan 2、5 汇合后接 HTTP 鉴权、方法、1 MiB 限制及 200/204 映射。Plan 7 在 serve 启动前注册全部方法。Plan 8 复验组合与浏览器闭环 |

在仅含 Plan 1 的基线上必须能编译、运行全部本计划用例。若其他分支先合入，逐处合并入口、模块声明、帮助和测试表，保留已交付行为，不以整文件覆盖解决冲突。除非共同接口确需变更，不要求先合入、拣选或重排其他计划。确需变更时先核对提供方、消费方和并行分支，在同一 PR 同步契约与回归。

### 1.2 两种 RPC 的协议裁决

对照本地 `internal/rpc/{server,registry}.go`、`internal/controlplane/webfrontend_rpc.go`、`docs/prd/feature-inspect-rpc.md` 的关线注记及 [延后登记](../../deferred.md)。两条协议即使方法同名也分别投影。

| 行为 | `arbitrate -rpc` 的冻结 stdio 方言 | 资产面，供后续 `POST /rpc` 调用 |
| --- | --- | --- |
| 入口与标识 | 串行处理三方法，`id` 为有符号 64 位整数。缺失、null 或 0 按零值处理，照常分发，响应省略零 id | Plan 1 的 `RawValue` 信封。缺 id 的合法通知不分发、不回包，显式 null 是调用。保留字符串转义与数字原文 |
| 解析与路由 | 非法 JSON、数组或类型不匹配（如字符串 id）→ -32700。顶层 null 按空请求处理，版本缺失或不对 → -32600。空方法同未知方法 → -32601 | 非法 JSON → -32700。批量、标量、字段类型错误、版本错误或空方法 → -32600。未知方法 → -32601 |
| `session/list` | `id / updated_at`，按可读仓库列举，`-no-save` 不隐藏已保存的会话 | `sid / title / started_at / last_at` 等浏览字段，读取宿主指定仓库 |
| 错误与流 | 通知仅用于 `agent/event`。Agent 失败结束本请求，返回一次 -32603 | 只读调用，失败返回 `RpcError`，无 Agent、无事件流 |

**本阶段裁决**　按用户确认，M5 拆分摘要与锁定源码有差异时，以本地锁定源码的实际调用链为准。以下判据用于实现和验收，并在实施 PR 按项目流程同步 [M5.1 摘要](../../plans/m5-surfaces.md) 的相应条目。

- `server.go::handleInfo/handlePrompt/eventLine` 决定 stdio 报文。info 仅含 T5 四个字段（session_id 可省）。prompt 事件流包含 `tool_delta` 通知，Agent 异常仅返回错误响应。不得把 print 模式的事件或资产面的信封套到 stdio。
- `methods/stats.go::cache` 与 `TestStatsCache` 决定资产查询的 `cost_usd`。查询时估算与 D04 逐轮锁定的历史账本分开，账本写入、恢复与其他入口保持原状。
- 以上裁决不引入旧数据兼容。Rust 自有 Schema、零 Go、权限和品牌边界仍生效。上游测试中直接构造的空宿主、临时文件和真实 CLI 各自按对应入口验收。

## 2. 执行任务

各任务先按 §3 写 Rust 失败用例，确认失败原因后实现、运行定向测试并记录结果。T1、T2、T5 可分别启动。T3、T4 依赖 T2，T6 依赖 T5，最后完成 T7。新增路径均相对仓库根或表中所属模块。

### T1 接通 `arbitrate keys`

- [x] 在 `src/cli/mod.rs::entry` 将 keys 从 `Entry::Stub` 移到预分发动词，早于顶层帮助扫描和 flag 解析。接入 `subcommands::run_with_cron_options`，新建可注入输出流的 `keys::run`，返回 `SubcommandExit`。不初始化 provider、项目、会话、TUI、调度或向导。同步根帮助，保留顶层 flag 集合。
- [x] 对照 `cmd/seek/main.go:919–933`、`internal/keyscli/keyscli.go`、`internal/keymap/{actions,keymap}.go`。无参向 stderr 打帮助并返回 2。未知子命令向 stderr 打诊断和帮助并返回 2。`help/-h/--help` 作首个子参数向 stdout 打帮助并返回 0。已打印的用法与校验错误走 `Exit(2)`，路径解析或编码等系统错误走 `Fail`，由上层一次打印并返回 1。
- [x] list、actions 分别用 [FlagParser](../../../src/cli/args.rs) 解析布尔 `json`，保留单双横线、赋值、重复、`--` 与首个位置参数停止规则，剩余参数忽略。未知 flag、非法布尔、叶子帮助均按各自用法输出到 stderr 并返回 2。
- [x] `list` 用 `Paths::user_keybindings` 和 [keymap::load](../../../crates/arbitrate-core/src/keymap.rs) 接收并丢弃警告，按 `snapshot()` 显示有效绑定。文本表头 Action/Key/Source，前两列宽 22/16。JSONL 每行一个 `{Action,Key,Source,Description}`，来源为 `default` 或 `user`。缺文件与错误配置遵循 core 的默认值和有效覆盖行为。
- [x] `actions` 按 `all_actions()` 的稳定顺序列默认值，与用户配置无关。文本表头 Action/Default/Description、相同列宽及覆盖示例，路径用 `~/.arbitrate/keybindings.toml`。JSON 为单一数组 `[{Action,Default,Description}]`。两者使用 `Action::as_str()`，保留字段大小写。
- [x] `check` 只取首个参数，非空且不以 `-` 开头才作为路径，否则检查默认文件。其余参数忽略，`-h` 也真正校验。调用 `keymap::check`，无问题（含缺文件）输出 `ok: <path>` 到 stdout 并返回 0。否则逐条写 stderr 并返回 2。

### T2 资产面公共入口与错误模型

- [x] 复用 [types.rs](../../../crates/arbitrate-surfaces/src/rpc/types.rs) 与 [registry.rs](../../../crates/arbitrate-surfaces/src/rpc/registry.rs) 已实现的 `Request::validate/is_notification`、`Response::{result,error}`、`RpcError`、`MethodFn`、`Registry::{register,dispatch}`，保留覆盖注册语义及已有 [contracts 测试](../../../crates/arbitrate-surfaces/tests/contracts.rs)。不再造第二个 Registry。
- [x] 在 `rpc` 导出 `async fn dispatch_asset(registry: &Registry, body: &[u8]) -> Option<Response>`。先校验完整 JSON，再要求顶层为对象并从原始字节解信封，禁止将数组按结构体字段顺序解码，避免经 `Value` 重编码 id。不可恢复 id 时用 `raw_null_id()`，验证错误回显可恢复 id。**先验证再判断通知**。合法通知返回 `None`，其余返回 `Some`，result/error 互斥，保留 null、false、0 与空字符串。HTTP 状态和请求体上限由 Plan 6 实现。
- [x] `rpc::methods` 提供 `register_all(&mut Registry)` 作为 Plan 7 默认入口，以及 `register_all_with(&mut Registry, Paths, Store)` 供隔离测试和显式绑定已有会话目录的宿主使用。按 `Sessions / Memories / Projects / Hooks / Stats` 五族注册 3+3+2+2+2 项，允许裸 Registry。默认构造零磁盘访问。每族首次需要会话仓库时独立解析并只读探测根目录，缓存该族的初始化结果。初始路径被普通文件阻断等真实故障固定为 -32603，即使之后修好，已失败的族也不重试。正常初始化后每次重新读取业务数据，不缓存单次业务读错。会话仓库解析失败不得影响纯记忆查询。Rust 的 `Store::resolve` 只计算路径，不能用 `ensure_dir` 探测。默认入口首次遇到目录不存在时视为空库，后续可读到新建数据。显式注入入口约定目录已由宿主准备。注入的目录或默认入口已访问过的现存目录随后消失时，资产列表按 `TestStoreListFailureIsPlainError` 报 -32603，在资产适配层区分该情形，保留其他调用方原有语义。用 `Arc` 共享只读依赖，阻塞文件操作移入 `spawn_blocking`，不跨等待持有注册表锁。
- [x] 参数缺省或 null 按各方法默认值处理。字段级 null 也按零值或未指定处理，例如可选 sid 选最新，cursor 从头，limit 用默认值，follow 关闭。必填 sid、name、project_id 为 null 仍按缺失报 -32602。需要解码时先限定对象，拒绝按字段顺序排列的数组，忽略未知字段。形状、类型、必填值、格式、范围错误在 I/O 前返回 -32602。无参数的 `session/list` 依上游直接忽略 params。`sid` 按 `methods/session.go::checkSID` 拒绝必填空串及含 `/`、反斜线或 `.` 的值。其余非空值在进入文件系统前再经 [session::validate_id](../../../crates/arbitrate-state/src/session/model.rs) 检查，符合协议但不可能对应 Rust 文件的标识按会话不存在返回 -32001 和原 sid，不拼接任意路径。用于查找或过滤的非空项目 ID 限 16 位小写十六进制，空串按各方法的必填或默认语义处理。有效但缺失资源分别为 -32001 `data={sid}`、-32002 `{project_id,name}`、-32003 `{project_id}`，默认查找无结果时对应 ID 为空串。真实读取、校验或内部错误为 -32603，保留 -32004/-32005，禁止虚构权限或限流行为。
- [x] 列表与 tags 用空数组，不返回 null。时间用 `state::atomic::format_rfc3339_utc` 从 Unix 秒投影，超出可格式化年份 0000–9999 时按投影失败返回 -32603，禁止把 `Unix seconds: …` 诊断串传给页面。序列化和 DTO 适配在 surfaces 内完成，不改磁盘格式。

### T3 会话与统计，只读 5 项

- [x] **`session/list`**　复用 [Store::list](../../../crates/arbitrate-state/src/session/store.rs) 的更新时间倒序、同时间 ID 升序和单文件错误隔离。返回 `{sessions:[{sid,title,started_at,last_at,turns,tool_calls,model,parent_id?,cwd?}]}`，时间分别取 created_at、updated_at。含分叉，不混入子代理树，忽略 `include_subagents`。逐文件跳过头行，在前 32 条非空消息内寻找首条 user，取首行再 trim，超过 80 个 Unicode 标量截前 80 个加 `…`。未找到、读取失败或找到前遭遇坏行则标题为空，找到后立即停止。避免用会解析全文件的分页 API 生成标题。
- [x] **`session/get`**　要求 sid。仅 `load_header`，返回 `{header,turns,cumulative_usage}`，空会话合法。按 `internal/session/session.go::Session` 映射 header 的 schema_version、id、created_at、updated_at、model、yolo、cwd、turns、tool_calls、usage 及相应的可选元数据，禁止夹带 messages。顶层 turns 和 cumulative_usage 取同一份头记录。
- [x] **`session/messages`**　要求 sid。`cursor` 为非负十进制消息序号字符串，缺省或空串从 0 开始，非法、负数、溢出拒绝。`limit` 默认 50，显式取 1–500。调用 `read_messages_page`，用 `raw_messages` 与 `has_more` 返回 `{messages,next_cursor?}`。下一游标为偏移加实际返回条数的字符串，末页省略，越界空页。遵循 Schema §2.6 的未提交完整行可见、EOF 半行跳过、已提交损坏报错规则。
- [x] 对照冻结页面 `loadMeta/loadMsgs/appendMsg`。按行投影 role、content、tool_call_id、name 与工具调用，将扁平 `DiskToolCall` 的 id、kind、name、arguments 映射为 `{id,type,function:{name,arguments}}`，arguments 保持字符串；保留 reasoning_content、predicted_next、附件引用及其他有效附加字段，不读取附件本体，不重写磁盘。
- [x] **统计共用**　`stats/cache` 与 `stats/friction` 均接受可选 sid，缺省或空串选最新有效会话，空库 -32001。协议非法 ID、合法缺失、读取故障按 T2 分流，不回退到其他会话。
- [x] **`stats/cache`**　只读头，返回 `{sid,model,usage,hit_ratio,cost_usd}`。usage 保留 [Usage](../../../crates/arbitrate-core/src/types.rs) 的 prompt_tokens、completion_tokens、total_tokens、prompt_cache_hit_tokens、prompt_cache_miss_tokens（含 0）。命中率用 `Usage::hit_ratio()`。按 `internal/rpc/methods/stats.go::cache` 用 `pricing::cost(header.model, pricing::current_tier(now), header.usage)` 在服务端按查询时费率计算 `cost_usd`，无论头中锁定成本为零、非零或缺省。只需 `load_header`，不扩展 state 的成本字段读取接口。测试固定时刻并按价表独立推导预期，断言持久化成本和 Tracker 均未改动。
- [x] **`stats/friction`**　按 Rust 会话只读语义用 `Store::load` 取已提交消息，复用 [friction::fold](../../../crates/arbitrate-agent/src/friction.rs)，返回 `{sid,summary:{turns,tool_calls,tools:{<name>:{calls,errors,denied,repeats}}}}`，空工具映射为 `{}`。损坏按该读取模式报告，禁止调用 resume、repair 或截断。

### T4 记忆、项目与钩子，只读 7 项

- [x] **项目枚举**　对照 `internal/memory/project.go::ListProjects`。在 [state::memory](../../../crates/arbitrate-state/src/memory/project.rs) 复用既有只读枚举和共享锁，在独立的浏览入口隔离单个坏项目，正常项目仍可列出。保留 `ProjectMemory::list_projects` 既有严格调用语义。目录缺失视为空，根目录读取失败返回 -32603。非项目目录跳过，损坏或未知版本不得解析为有效数据，不绕过 `RecoveryRequired` 修复文件或创建锁。按 ID 排序，以 manifest 的 abs_path、created_at、updated_at 对应 root、first_seen、last_seen（last_active_at）。可省略 ID 的方法取最近活跃项目，同时间取 ID 最小者。
- [x] **`memory/projects`**　按 `memoryListParams` 校验 params 形状和 project_id 字段类型，对字符串不做 ID 格式校验，也不用该字段筛选项目，返回 `{projects:[{project_id,root,last_active_at,memories}]}`，按最近活跃时间降序。计数取活跃集 `entries()`，包含 stale，排除归档。**`memory/list`** 接受可选 project_id，返回 `{memories:[{name,tagline,updated_at,pinned?,stale?}]}`，按 name 升序，stale 来自 stale_since。
- [x] **`memory/get`**　可选 project_id，必填非空 name，先校验再按名称精确 `get`。返回 name、tagline、content、tags、created_at、updated_at、last_recalled_at、recall_count 及适用的 pinned、stale、auto_sourced。无来源记录时省略可选 `source_session_id`。读取不触发召回、计数、清理、GC、touch 或 manifest 刷新。
- [x] **`project/list`**　接受缺省、null 或对象，对象内所有字段忽略。返回 `{projects:[{project_id,root,last_active_at,sessions,memories}]}`，按项目 ID 升序。一次 `Store::list` 按 `Store::list_project` 的归属规则聚合有效头，仅计无 parent_id 且 cwd 非空的主会话，用 `paths::project_id(cwd)`。按 Schema §7 区分记忆标记与会话路径身份，禁止为匹配计数改写项目标记。
- [x] **`project/get`**　必须指定 project_id。返回 `{project_id,root,first_seen,last_seen,sessions,memories,agents_md_path?,hooks_toml_path?}`。只检查该项目根下 `AGENTS.md` 和 `paths::project_hooks_toml` 是否存在，不向祖先搜索。根已移除仍返回元数据，省略不可用路径。
- [x] **`hooks/list`**　可选 project_id。未指定且无项目时仅展示用户配置，显式未知项目 -32003。项目和用户文件缺失各自视为空，其他读取或 TOML 解码失败 -32603。复用 [Config::decode/merge/summaries](../../../crates/arbitrate-agent/src/hooksconfig.rs)，保留有效条目、事件及声明顺序，同事件项目先于用户，同名不去重。返回 `{hooks:[{name,event,command,source,tool,timeout_ms}]}`，source 为 project/user，tool 去空白后为空则填 `*`。只展示配置，不发起信任请求、不写信任库、不做 shell 检查或执行，也不放宽实际执行时的信任门禁。
- [x] **`hooks/audit/tail`**　可选 `from_ts`（RFC3339，含起点）、`project_id`、`limit`（默认 100，1–1000）、`follow`（true 拒绝，false 可用）。非空时间接受时区偏移及小数秒，可复用 `routines::trigger::parse_rfc3339_to_unix_secs` 并补严格格式校验，非零小数截止须排除该整秒。按日志顺序先筛时间和项目再取最后 N 条，保留原顺序。无日志返回 `{entries:[]}`。
- [x] 对照 `internal/hooksconfig/audit.go::ReadAuditLog`，在 [审计模块](../../../crates/arbitrate-agent/src/hooksconfig/audit.rs) 提供仅供浏览使用的只读逐行入口，复用共享锁和 Rust `AuditRow` 校验，不改变 `AuditLog::read/query` 的严格语义。按单行 1 MiB 扫描缓冲上限处理（含行结束符，非整份日志上限），空白、JSON 损坏或残缺行跳过，完整的末行无 LF 仍参与。无法打开（文件缺失除外）、读错、超限返回 -32603。仅接受版本 1 的 Rust 行，缺失或未知版本按 Schema §6.2 报错，不解析旧格式。上游无法解析字符串 ts 时保留该条的场景不移植，Rust ts 只接受 i64 秒。
- [x] 项目过滤只在指定 ID 时打开会话仓库，按请求缓存 sid → header.cwd 的归属判断。空、无效、缺失及读不到头的会话跳过，分叉也按其 cwd 判断，合法但无匹配的项目返回空。输出 `entries` 各项由 RFC3339 的 ts 和展开的 `AuditEntry` 组成，去掉 schema_version，本项目 Schema §6.2 未记录的可选 `subagent_sid` 不伪造。

### T5 stdio 三方法与事件流

- [x] 在 `rpc::stdio` 实现并重新导出 `StdioServer`，借用单一 [SessionRuntime](../../../crates/arbitrate-agent/src/session.rs)，接收有效 model、yolo、可选只读 Store、持久化状态与取消信号。协议处理允许注入读写流，根 CLI 拥有进程 I/O 和 runtime 的关闭责任。不查资产 Registry，不增加批处理、独立监听端口、能力协商或 ACP 方法。
- [x] 对照 `internal/rpc/server.go::Serve/dispatch/write`。按行读取 NDJSON，仿 4 MiB Scanner 缓冲区，按字节计入行结束符，满缓冲仍无 LF 则报读错，不能先无限读入再判断。处理 CRLF、无尾 LF 的最后一行、空行跳过和连续请求。每条写成一行并立即 flush，单写者串行化通知和响应，保持顺序。按源端结构体解码规则处理字段名大小写、重复字段先后赋值和标量 null（保留原值）。`agent/prompt` 参数必须按对象解码，禁止把 `["text"]` 按位置解成合法参数。单条协议错按 §1.2 回复并继续，EOF 干净退出，超长行、读写失败和取消走终止与清理。
- [x] **`agent/info`**　返回 `{version:"0.9.0",model,yolo,session_id?}`，version 沿用冻结协议常量，非根 CLI 产品版本。**`session/list`** 调 `Store::list`，返回 `{sessions:[{id,model,updated_at,turns,tool_calls,parent_id?}]}`，时间 RFC3339。忽略单文件错误，仓库故障 -32603。两者均不访问模型。
- [x] **新会话首次可见性**　`server.go::saveSession` 只在 TurnEnd 保存。新建且启用保存的 RPC 会话在 info 中立即有 ID，首个成功提交前 `session/list` 看不到该 ID。仅查询、参数错误或首轮未提交就退出不能留下空会话。已有零轮会话、续作和其他入口保持原行为，禁止过滤所有零轮记录或退出时删文件。
- [x] **截断响应**　`pkg/agent/agent.go:693–701` 在 `finish_reason=length` 时先报 ErrorEvent，再发内部 TurnEnd。`server.go::handlePrompt` 已在前者返回。按此语义，仅在 RPC 宿主启用截断轮不提交的策略，在 [Agent 的提交点](../../../crates/arbitrate-agent/src/agent.rs) 依据结构化 finish 判断。保留内存上下文，跳过该轮的 sink 提交与 committed 游标推进，不计入 Tracker 或首次发布。后续正常提交仍带上未持久化的消息，先前成功轮次不回滚。不可依靠流消费者取消和提交之间的时序竞争，其他入口的截断处理保持不变。
- [x] [SessionBuilder](../../../crates/arbitrate-agent/src/session.rs) 当前在启动成功时调用 `store.create`。为新建 RPC 会话提供默认关闭的延迟发布选项，保留稳定 ID 和保存模式的权限、工具、钩子装配。由 Ledger 持有待发布的 Store 与 Session，首次提交按现有元数据和记账规则一次性使用 `Store::create_committed_at` 锁内判重并原子发布，保留返回的 writer 供后续提交。发布失败沿用账本失败通道，不能覆盖已有会话或返回成功。该选项不改变普通 `Storage::Create`、resume 或 no-save。同步覆盖待发布时的保存状态、首次失败、退出清理和非 RPC 既有启动用例。
- [x] **`agent/prompt`**　要求 `params.text` 为非空字符串，不擅自 trim。缺省、错误类型、空串返回 -32602。调用 `runtime.agent.prompt`，一个请求流处理完并等待 idle 后再处理下一条，保持历史。不走 print 的附件改写、建议输出、文本摘要或 `-json` 事件封装。
- [x] 每个可见事件用 `{jsonrpc:"2.0",method:"agent/event",params:{type,...}}` 发送，无顶层 id。事件可选字段按 `eventLine` 省略空值；最终响应保留必需零值。不得把 [print JSONL](../../../src/cli/json_out.rs) 的 AgentEnd 或 ErrorEvent 行直接写入 RPC 流。

| Agent 事件 | 通知或响应 |
| --- | --- |
| TurnStart、MessageDelta | `turn_start(index)`、`text_delta(delta)` 或 `reasoning_delta(delta)` |
| ToolExecStart、ToolDelta | `tool_start(id,name,args)`、`tool_delta(id,name,delta,reasoning)` |
| ToolExecEnd | `tool_end(id,name,result,bytes)`，bytes 取 UTF-8 字节数。工具失败以 error 取代 result/bytes |
| TurnEnd | `turn_end(index,prompt_tokens,completion_tokens,cache_hit_tokens,tool_calls)`，仅计该 turn |
| ErrorEvent | 终止本请求并回一次 -32603，排空剩余事件，不再发成功响应 |
| 其余事件 | 不产生通知。正常流结束后回一次 result |

- [x] 成功 result 为 `{session_id?,turns,tool_calls,prompt_tokens,completion_tokens,cache_hit_tokens}`。turns/tool_calls 仅累计本请求的 TurnEnd，token 取 `runtime.tracker.cumulative()`，cache_hit_tokens 对应 prompt_cache_hit_tokens。沿用现有 Ledger 在每个成功轮次提交消息、累计计数和锁定费用，续作恢复历史。不二次 `record`、另建 writer 或以本次计数覆盖全会话。`server.go::saveSession` 将本次请求计数写入上游列表使用的头。为保留该连接可见的行为，stdio 列出当前会话时以最近一次成功 TurnEnd 所属请求的 turns/tool_calls 投影，未发生成功提交前沿用已有头。独立资产查询和 Rust 持久化仍按 Schema §2 保留全会话累计值。禁用持久化时 info/result 均省略 session_id，不向外暴露临时 ID。`New` 的测试替身可不提供仓库，此时 list 返回空数组；真实 CLI 列表按 T6 读取。

### T6 接入根 CLI 与关闭流程

- [x] 对照 `cmd/seek/main.go::runRPC`，在 `src/cli/mod.rs::flag_route` 原 `-rpc` 位置进入实际运行分支。在 `src/cli/rpc.rs` 集中封装 RPC 选路与 I/O。使用同一胜出条件控制 [headless.rs](../../../src/cli/headless.rs) 的初始化和最终分流，不能仅凭 flags.rpc 提前绕开优先级更高的入口。
- [x] 保持预分发、帮助、互斥、快捷操作、theme 校验、list 顺序。之后按 `dream → autopilot → benchmark → RPC → ACP → goal → 普通模式` 分流。RPC 胜出时跳过 [unattended::Request::validate](../../../src/cli/unattended.rs) 的 goal 解析和无人值守授权，保留 autopilot 优先。若 Plan 3、4 已接线，沿用其真实分支。不要借新共享枚举重构所有入口。
- [x] RPC 复用 provider、storage、resume/continue、显式 plan、工具白名单、SessionBuilder、工作树、子代理恢复和普通 headless 启动调度门控。保持 `-no-cron-tick`、`-no-save` 等限制。使用既有非交互权限策略，不能因位置上出现 goal/acp 获得额外权限。以胜出入口为准，`-rpc acp` 不得启用 `SEEK_ACP_*` 的 provider、模型、YOLO、日志或 ACP 专属的跳过 tick 逻辑。禁止 TTY 向导、PATH 提示、项目授权读 stdin、管道 prompt 补齐和空 prompt 短路。即使同时带 `-p` 或 `-json`，协议输入输出仍独占 stdin/stdout。
- [x] 分开处理可读仓库和可写会话。`cmd/seek/main.go:1050,1674–1707,2273–2275,2906–2909` 在 `-no-save` 下仍传 store，但不传 activeSession。此时 Rust `runtime.store()` 为空，由 CLI 用同一解析规则提供只读 `Store`，不建目录、不创建 writer。`-no-save` 搭配 `-resume/-continue` 仍只读校验目标并继承 model/yolo/plan，按源码不注入该会话的旧消息、effort 与累计用量，采用新内存会话。此适配限 RPC，普通续作仍恢复历史并沿用 D04。保持 Schema §9.1 的无盘限制。
- [x] runtime 就绪后在普通 prompt 路由前进入 T5。监听提示 `arbitrate rpc: listening on stdin (JSON-RPC 2.0)` 只写 stderr 一次。读写要允许在输入仍打开时交互。空闲等待时也要响应宿主取消，避免把不可取消的阻塞 stdin 读留给 Tokio 运行时等待。连接失败时停止接单、取消在途工作并排空事件，完成 `wait_idle`、`runtime.shutdown()`、告警、startup 和 refresh 收尾，释放会话锁。正常 EOF 返回 0，协议错误本身不结束进程，启动、传输失败按根 CLI 错误通道报告一次并返回非零。
- [x] 在 [cli_scaffold.rs](../../../tests/cli_scaffold.rs) 迁移 keys、单独 `-rpc`、`-rpc acp`、`-rpc goal` 旧断言，改为验证真实帮助或可解析的 RPC 回复。保留 list 优先、非交互断言、未交付入口的显式失败。组合用例按胜出入口归属，`-dream -rpc`、`-benchmark=sample -rpc` 由 Plan 4 切换其预期。共享表不再有占位项时移除空循环及无用辅助函数，保持 Clippy 通过。

### T7 独立验收与交接

- [x] 在无 ACP、Dream、Benchmark、控制面实现的 Plan 1 基线上，使用注入的路径和临时 Rust 数据完成 12 项注册、调用和只读快照，使用真实 CLI 进程完成 keys 与 stdio。若本计划开始时兄弟分支已合入，仍以接口与测试无反向依赖作为独立性判据。
- [x] 合入前按最新目标分支对照 §1.1 复核共享文件，覆盖新接通入口与既有胜出入口。对发生冲突或实质变化的最终基线重新验证关联范围。向 Plan 6、7 交付 T2 的入口、响应/通知约定、默认及注入装配示例和 §3 的 Rust 用例位置，不等待 HTTP 或真实 serve 才验证方法。
- [x] 在 §3 补齐实际用例、结果、偏差与负责人。按 [代码评审流程](../../workflows/code-review.md) 完成实施评审，按 [项目流程](../../../AGENTS.md) 记录本地、原生 CI 和集成状态。归档只更新 [迁移进度](../../MIGRATION.md) 中本计划行与对应归档，保留并行计划的状态。

## 3. 行为覆盖与验收矩阵

以下为拟建或扩展的 Rust 测试目标，尚未执行。上游锚点均在 §1 的本地锁定提交，测试预期由协议、项目契约和自建数据推导。禁止使用真实凭据、用户目录、外部模型、Go 测试及黄金输出。新测试优先放在同名独立目标内，避免改动共享 fixture。

| 任务与上游测试或设计锚点 | Rust 目标 | 必须验证的场景 |
| --- | --- | --- |
| T1 · `internal/keyscli/keyscli_test.go::TestRun_*`、CLI J3/J15 | 根 `cli_keys`、`cli_contract`、`cli_scaffold` | 无参、帮助、未知、叶子 help 和非法值的流/码/单次诊断。表格、10 个动作稳定顺序、JSONL 对比 JSON 数组、大小写与覆盖来源。默认缺文件、损坏配置、显式路径、`check -h` 好坏两种结果。隔离 home，无 API key，旧目录诱饵不生效 |
| T2 · `internal/rpc/registry_test.go`、`internal/controlplane/webfrontend_rpc_test.go` 的信封部分 | surfaces `contracts`、新增 `rpc_assets` | 空表与注册后实际逐项调用，恰好 12 项。未知方法、解析和验证错误区分，含可按字段顺序解码的请求数组（-32600）、有参方法的位置数组（-32602）、可选字段 null 与显式 0、必填字段 null、可恢复 id、null、超大数、转义字符串、falsy 结果。计数替身证明合法通知零调用，并发分发不串请求。stdio 的 agent 方法在此为 -32601 |
| T3 · `methods/session_test.go` 的 List、Get、Cursor、PaginationWalk、TailReadConcurrentWithAppend、ErrorCodes | surfaces `rpc_assets`，state 的 session 测试 | 空会话、必填空 sid 和路径型 sid 为 -32602、安全但不存在的短 ID 为 -32001 且带 data.sid、损坏头隔离、首条 user 位于第 32/33 条、中文标题 80/81 字符、空标题。get 无 messages。页长缺省、1、500、0、501，完整走页与一次性预期顺序一致，整除末页、越界、坏 cursor、并发追加、半行、损坏、工具调用嵌套与附加字段保留 |
| T3 · `methods/{stats,stats_friction}_test.go`、D04 | surfaces `rpc_assets`，根 `cli_rpc` 的账本对照 | 指定/最新/空库、缓存零分母、固定查询时刻、切换费率、锁定成本与估算值不同，读取前后原账本不变，坏正文不阻塞只读头。工具重复、拒绝、失败、无工具的聚合。坏根连续调用失败。`TestStoreListFailureIsPlainError` 覆盖仓库消失后的 `project/list`、默认 `stats/cache` 均为 -32603，与初始空库和单文件损坏分开 |
| T4 · `methods/{memory,project}_test.go`、`internal/memory/project.go` | surfaces `rpc_assets`，state 的 memory 测试 | `memory/projects` 忽略任意字符串形式的 project_id、拒绝数字，`project/list` 忽略对象内全部字段。项目查询和筛选覆盖大写/路径/未知 ID、空库、默认最新、排序、tags 空数组、stale 与归档隔离、坏项目旁仍能列好项目。主会话/分叉、移动路径、根删除、可选路径。原严格枚举的坏 manifest 测试仍通过 |
| T4 · `methods/hooks_test.go::TestHooksList_*/TestHooksAuditTail_*` | surfaces `rpc_assets` | 项目优先、重复名称、无项目、无文件、坏 TOML、能展示但不能执行的命令。审计默认取最后 100、1/1000、0/1001、follow、时区与同秒小数。混合项目、分叉、无归属、缺日志、坏行夹在好行中、末行无换行、总量超过 1 MiB 的短行日志仍可查、单行超限、未知版本，过滤先于截尾。原严格读接口仍拒绝坏行 |
| T2–T4 · `TestNewSessionsFromEnvLazyResolve`、`TestEnvResolvedFamiliesStickyBrokenRoot`、冻结页面 §3.1 D | surfaces `rpc_assets` | 构造和查询前后比较目录树与文件内容，默认入口初始空根不建目录，之后写入可见，注入入口已备目录删除后报错。现有数据不改计数、权限、锁文件、信任、会话或审计。首调根目录被文件阻断、修复路径后同族仍失败，新族可解析，纯记忆查询不受影响。时间越界不得发出非 RFC3339 字符串。显式 sessions 覆盖路径、生效的 Rust 文件与旧目录诱饵隔离。逐字段断言页面直用 7 项，其余 5 项同样用真实注册调用 |
| T5 · `internal/rpc/server_test.go::TestServer*`、`server.go::eventLine` | surfaces 新增 `rpc_stdio` 及模块测试 | Info（精确字段集与版本）、UnknownMethod、PromptEmptyText、SessionListEmpty、PromptStreaming、ParseError、MultipleRequests。零/缺失/null/负数/字符串 id、顶层 null、数组、大小写与重复字段、非法版本、空方法、资产专用方法不可见。空行、CRLF、恰好装下与溢出 1 字节、无末尾换行、坏帧后恢复、写失败和取消 |
| T5–T6 · `cmd/seek/main.go::runRPC`、`server.go::handlePrompt/saveSession` | 根新增 `cli_rpc`，复用 [进程和回环替身模式](../../../tests/cli_json_ndjson.rs) | 真进程保持 stdin 打开，逐步发送 info → list → prompt → list → 第二次 prompt → list。首轮前新 ID 不在列表但已有零轮会话可见，首次提交后新 ID 可见。仅查询后重启无新增记录，首次提交失败不覆盖已有文件。每步限时读回，验证通知顺序、推理与工具增量、UTF-8 字节数、错误只有一次终态、历史复用、请求计数与累计 token 分离。两次单轮请求后，当前连接的 list 显示最近请求 1 轮，Rust 头累计 2 轮。重读 Rust 会话核验计数、锁定成本与锁释放，普通续作恢复历史，失败请求后仍可接 info |
| T5 · `pkg/agent/agent.go` 截断路径、`server.go::saveSession` | 根 `cli_rpc`、agent [session_runtime](../../../crates/arbitrate-agent/tests/session_runtime.rs) | 首轮 length → info/list → 正常 prompt。仅一次 -32603，无后续 turn_end 或成功响应，新会话仍不可列。下一轮保留上下文，累计 token 排除截断轮。另测已成功一轮后再截断，记录和费用不回退。普通入口仍按原时机发布和提交 |
| T5–T6 · `cmd/seek/main.go` 的 store/activeSession、D10/D12 | 根 `cli_rpc`、[cli_session_nosave](../../../tests/cli_session_nosave.rs) | `-no-save` 用 `snapshot_tree` 对照 SEEK_HOME、独立 SEEK_SESSIONS_DIR、项目 `.arbitrate` 初始不存在及已预置两种情况。list 空库为 `[]`、已有会话可见，info/result 无 ID。`-resume/-continue` 验证旧消息和 token 不进入本轮。未信任的项目配置不启动子进程，复用既有授权正例保护，三处零自动写盘 |
| T6–T7 · Plan 1 入口优先级与现有 headless 生命周期 | 根 `cli_rpc`、`cli_scaffold`、`cli_contract` | RPC 胜过 acp/goal/print，败于 list、dream、autopilot、benchmark。覆盖真实或尚未交付的胜出入口。给 `-rpc acp` 注入互斥的 ACP 模型、YOLO 和 trace 路径，断言 info、权限、调度与无 trace 副作用。TTY 与非 TTY、无授权读取、stdout 无杂音、断管或取消后收尾。原 JSONL、cron、resume、权限与工具白名单不回归 |

表中 `methods/` 相对本地 `internal/rpc/`。每个有参数的方法均覆盖非法参数与适用的缺失资源，校验错误码及 data。使用 [tests/support](../../../tests/support) 的隔离进程、临时目录和本机回环 MockHttp。surfaces 内用现有依赖、自有临时根与可控替身，单元测试不得并发改写进程环境。进程交互要有有限等待和失败清理，禁止依靠固定睡眠判定完成。

## 4. 本地验证与交付条件

本计划是 **M5 中间计划**。以下命令供实施时在仓库根运行。开发中按任务选取定向目标，最终回归已包含这些目标，同一有效基线不重复执行。

```sh
cargo test --locked -p arbitrate --test cli_keys --test cli_contract --test cli_scaffold -- -q
cargo test --locked -p arbitrate-surfaces --test contracts --test rpc_assets -- -q
cargo test --locked -p arbitrate-surfaces --test rpc_stdio -- -q
cargo test --locked -p arbitrate-agent --test session_runtime -- -q
cargo test --locked -p arbitrate --test cli_rpc -- -q
```

最终本地门禁覆盖根包入口与所有集成测试、surfaces 全部协议、state 的会话和记忆、agent 的运行时/钩子/摩擦、core 的键位/路径/用量与 tools 的时间解析及工具调用。根包完整回归包含 `cli_json_ndjson`、`cli_cron_startup`、`cli_pathprompt`、`cli_plan_resume`、`cli_session_nosave`、`cli_unattended`、`cli_tools_whitelist`、`assets` 和 `dependency_graph`。

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --locked -p arbitrate -p arbitrate-surfaces -p arbitrate-state -p arbitrate-agent -p arbitrate-core -p arbitrate-tools -- -q
```

- 仅复用 provider/TUI 既有接口，其入口回归由根包覆盖。若改动相关实现，补齐对应 crate 全部测试。T5 的可选策略必须在关闭时保持既有 Agent 行为。若需要改变共享提交语义或无法证明隔离，按下述规则执行全工作区门禁。影响扩至公共分发架构、共享测试设施、依赖或构建配置，出现范围外回归或无法界定影响时，按 [计划评审规范](../../workflows/plan-review.md#执行计划的本地验收范围) 将最后一条升级为 `cargo test --workspace --locked -- -q`。Plan 8 在全部分支汇合后执行阶段收口。
- 按 [代码评审规范 §7.4](../../workflows/code-review.md) 监控编译、单测试二进制和多目标命令，保留超时与复测证据。实施 PR 仍需 Linux、macOS、Windows 三平台原生全工作区 CI，交叉检查不能替代。纯 Markdown 计划编写不运行 Cargo 或触发 CI。
- 交付时确认 T1–T7 与 §3 均有实际证据，三方法与十二方法互不串用，两个 CLI 入口无占位，其他计划可继续独立交付。评审、实现、CI、合并与阶段签收分开记录。

## Review Status

- 状态：已通过（已冻结）
- 计划基线：§1–§4 及标题引言，取 `## Review Status` 之前全部字节，任务复选框统一为空，SHA-256 `86f539119018a3153e6b3e20bd6f0b689362d373ac8460bc27be2262d80721dd`
- 本次阶段：独立全量复评
- 轮次：正式完整评审 2/3，独立全量复评 2/3（起点为首评通过的正文 SHA-256 `2076c05eae92e667f6ced8f4542c5dd69dc5d8be7ce8f53c415b75e6bdc63f62`，新增发现见 P2-R05–R08）
- 本地验收范围：M5 中间计划，§4 六个包完整回归、根 CLI 与跨模块集成，按风险升级工作区
- 评审基线：§1 所列总纲、M5.1、CLI、Schema、Rust `38a542a`，本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`，按用户本轮指令以源码裁决阶段差异
- 功能覆盖：§3 记录本地源码和同包测试 → T1–T7 → Rust 验收场景。后续承载与集成按 §1.1 交接
- 完整评审覆盖及复核：正式评审与独立全量复评均已完成各自的第二轮复核。两位未参加首评的评审者分别核查 CLI/stdio 和资产面，主评交叉核查共享接口、验收和最终修正，三方法、12 项注册、CLI 优先级、存储边界、并行依赖、测试目标与文内链接已静态核对
- 已解决 P1：P2-R01（§1.2、T5，按 server.go 固定 info、tool_delta 和错误响应），P2-R02（T5–T6，按 main.go 区分无保存时的列表与写会话），P2-R03（T3，按 TestStatsCache 区分查询估算与 D04 账本），P2-R04（T2、T4，按 checkSID 和 ReadAuditLog 区分协议校验、只读浏览和严格存储）。对应验收用例已列入 §3
- 独立复评已解决 P1：P2-R05（§1.2、T2、T4，数组与 null 分类、项目参数例外、时间及单行边界），P2-R06（T2，按族区分首次仓库故障与业务读取错误），P2-R07（T5，首次发布、列表计数及截断后继续对话），P2-R08（T6，RPC 胜出时隔离 ACP 环境）。已复核 §3 对应场景、§4 测试目标及 Plan 1 基线可用接口
- 未解决 P0/P1：无
- 延后 P2：无
- 结论：通过并冻结，可在用户授权后实施。Plan 2 仅依赖 Plan 1，允许与 Plan 3、4、5 并行。仅做静态评审，未执行 Rust 测试或 CI。

## 实施记录（§3 对照，2026-12-30）

基于 `38a542a` 独立实现，未引入 Plan 3–5 的接口。静态核对本地 Seek 锁定版，M5.1 与 §4 已同步 stdio 报文、只读列表和成本口径。以下是实施验证状态，独立于上方计划冻结结论。

| §3 范围 | Rust 证据与本地结果（macOS arm64） |
| --- | --- |
| T1 | 根 `cli_keys` 3 项、`cli_contract` 10 项及 `cli_scaffold` 11 项通过，包含预分发、动作顺序、配置覆盖、独立校验与优先级 |
| T2–T4 | surfaces `rpc_assets` 17 项通过，含 `rpc_assets/groups.rs` 6 项。覆盖原始 id 与通知、懒初始化、分页、5 族注册与 12 项调用、只读快照。首次 echo 替身错误解包空参数，修正为按公共信封的缺省参数返回 null，保留原始响应断言 |
| T3–T5 | state 单元测试 170 项、agent `hooksconfig` 13 项、`session_runtime` 39 项、surfaces 单元测试 2 项通过。包含固定费率查询、逐行审计、坏项目隔离、首轮冲突不覆盖、截断后继续、工具增量与 UTF-8 字节数 |
| T5–T6 | 根 `cli_rpc` 覆盖进程交互、首轮发布与续作、截断、只读恢复、真实工具、调度与 Unix 中断。使用既有 `support/host.rs` 注入 DeepSeek 回环端点，单独核对 TTY 下的推理事件。兼容接口只发文本。surfaces `rpc_stdio` 保留前导空格断言并区分 Agent 追加的工作流提示 |

**交接**　Plan 7 启动时在空 `Registry` 上调用 `rpc::methods::register_all(&mut registry)`。已有宿主目录可调用 `register_all_with(&mut registry, paths, store)`。Plan 6 在鉴权及请求体限制后调用 `rpc::dispatch_asset(&registry, body).await`，`Some(response)` 对应 200，合法通知 `None` 对应 204 且不触发方法。参考 `crates/arbitrate-surfaces/tests/rpc_assets.rs` 的 `Fixture::registry` 与 `call`。stdio 的 `StdioServer` 独立处理三方法。

### 代码评审与交接（2026-12-31，macOS arm64）

独立复评时远端 `main` 为 `38a542a`。共享入口、帮助、命令注册、会话装配和分发优先级已复核。Plan 6、7 可按上文交接独立接入。

正式评审修复了输出阻塞时的取消退出、首次发布冲突的检查点保护、时间投影与游标范围问题。补齐真实工具增量、查询前后账本、并发分页与目录隔离证据。独立复评修复了 stdin 读错时在途请求未取消的问题，补测无显式 provider 和 model 时的 ACP 隔离。

独立复评时 `cli_rpc` 14 项、`session_runtime` 40 项、`rpc_assets` 19 项、`rpc_stdio` 9 项通过。全工作区 2,169 项通过、0 项失败、9 项按原设置忽略。

推送前整合已合入 Plan 3 的 `main @ 49d92fd`，复核 `-rpc acp` 优先级、ACP 默认值隔离与真实 ACP 入口。时限调整和整合后的本地回归 2,207 项通过、0 项失败、9 项忽略，首次整合回归的偶发失败及复测见[代码评审记录](../../reviews/m5-plan2-keys-rpc-code-review.md)。实现提交 `2e734a2` 已通过 Linux、macOS 和 Windows 原生 CI，[归档](../../archive/m5-plan2-keys-rpc/README.md)已完成，待合并。

### 冷启动时限调整（2026-12-31）

按用户在独立复评后的指令调整以下期限。调整前的失败和验证记录保留在下文。产品仅修改共享 MCP 默认发现时限，不改变 stdio RPC 协议、模型请求期限或已就绪后的工具调用语义。

| 路径 | 原时限 | 当前时限 |
| --- | --- | --- |
| `DiscoveryOptions::default()` 的单服务发现 | 15 秒 | 45 秒，连接、初始化、列举共用。多个失联服务串行时，每个最多多等 30 秒。显式期限及取消优先，调用仍为 60 秒 |
| `cli_rpc` 首次请求、初次流就绪、背压首字节、含启动的一次性子进程 | 15 秒 | 60 秒。已就绪后的独立请求、退出、信号及断连检查仍为 15 秒 |
| `rpc_assets` 的隔离子进程、`mcp_mock_selftest` 的正常进程交互 | 10 秒、5 秒 | 60 秒。模拟卡死仍为 200 毫秒，原回收断言保留 |
| `mcp_client_stdio` 的直接初始化 | 8 秒 | 跟随产品默认发现期限 45 秒。工具超时用例仍为 250 毫秒 |

`registry_mcp::discovery_allows_cold_start_but_honors_explicit_deadlines` 先在原默认值上失败。新增回归核查两项默认值，并为不返回的连接指定 25 毫秒，验证及时产生诊断且不注册服务。最新结果见[代码评审记录](../../reviews/m5-plan2-keys-rpc-code-review.md)。

### 开发期本地回归结果（2026-12-30，macOS arm64）

**全工作区回归通过**。在 `38a542a` 加当前实现的工作树上，Cargo 返回 0，覆盖 205 个测试二进制及 9 个文档测试目标。标准测试汇总为 2,161 项通过、0 项失败、9 项按原设置忽略。两个自定义测试入口另按退出码验证。格式、Clippy 和差异检查通过。T7 的本地功能验证完成，合入前共享入口复核、正式代码评审、三平台 CI 及集成仍待执行。

- 本次按已有启动延迟将外层监控预算设为总计 90 分钟、单目标 15 分钟。未修改产品及测试内的超时、并发数或断言。原目录定向复测 `cli_rpc`、`rpc_stdio`、`agent_session_mcp` 和 `asset_checkout` 共 22 项通过。
- 旧目录 `target/debug/deps` 有 1,055,752 个目录项，枚举文件名耗时约 7.3 秒。原目录全量运行中，`assets` 启动约两分钟时，采样全部停在 macOS `_dyld_start`。停止该轮后，用独立目录及与 CI 一致的非增量编译设置重新验证。无法单独归因于目录大小。
- 对照构建首次运行 `--version`、RPC 监听、MCP 初始化分别耗时 29.28、29.31、28.13 秒。RPC 监听后约 0.2 毫秒即返回 info。同一批程序再次启动均在 40 毫秒内完成。首启等待足以耗尽 15 秒的首条回复和 MCP 发现期限。未确认系统装载慢的更底层原因。
- 对照目录位于 `/private/tmp`，属于 macOS 沙箱可写范围，导致 `autopilot_fleet` 与 `sandbox_trampoline` 的目录隔离检查失败。另有 `bgjob` 并发管道用例一次返回状态 9 且无输出，耗时约 3 毫秒，原因未确定。改用仓库内独立目录后，以上三项目标在定向复测与完整回归均通过。
- 最终命令为 `cargo test --workspace --locked --no-fail-fast --config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N -- -q`。同参数先用 `--no-run` 编译，另用 `--list` 观测装载耗时。冷编译 51.45 秒，完整执行约 3 分 7 秒。原始清单、锁文件、CI 配置和冻结资产保持不变。

### 先前验证记录（已复测）

- `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings` 与 `git diff --check` 通过。清单、锁文件、CI 配置和冻结资产未变更。
- `cargo test --workspace --locked --no-fail-fast -- -q` 未通过。共享会话提交路径触发工作区回归。冷编译及多个进程启动等待期间仍有目标完成，总预算从 45 分钟一次调整到 90 分钟。约第 59 分钟，`asset_checkout` 启动 10 分钟未输出测试结果，按单目标上限终止该进程和对应 Cargo。先前 `tests/agent_session_mcp.rs` 的 `trust_and_prefix_survive_reassembly` 在约 15 秒后报 `fixture__raw` 未注册，原因待复核。
- 定向 `cli_rpc` 首次接入后曾通过 6 项，另 1 项兼容接口推理预期已按上文修正。拆分后 TTY 回环推理测试和宿主入口通过，7 项产品进程用例在首条回复前等待 15 秒超时。单独执行 `arbitrate --version` 也曾等待超过 15 秒，下一次立即返回。在相同测试期限内受控复测一次，7 项仍超时。未降低断言或放宽测试内期限。
- `rpc_stdio` 首轮 8 项通过，1 项因工作流提示断言失败。修正后进程启动超时，约第 10 分钟的 1 秒采样显示主线程 860 个样本均位于 `_dyld_start`，尚未进入测试代码。按单目标上限终止。受控复测一次，等待启动约 8 分钟后 9 项全部通过，用例执行耗时 0.22 秒。采样只说明该进程阻塞位置，其他进程问题需分别复核。
