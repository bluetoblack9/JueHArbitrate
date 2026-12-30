# M2 持久化 Schema、单写者提交边界与禁写矩阵规范

本文档为 M2.1–M2.5 共同遵循的单一事实源磁盘 Schema 与持久化行为规范。所有字段名、数据类型、默认值、原子写协议、锁生命周期与读取恢复语义均在此固化。

- 共享领域类型来源：`crates/arbitrate-core/src/types.rs`（`Usage`、`Message`、`ToolCall`、`ImagePart`、`FilePart`）
- 路径布局唯一事实源：`crates/arbitrate-core/src/paths.rs`（`Paths`、`project_id`、`canonical_project_root`、`normalize_canonical_path`）
- 状态层解耦契约：`crates/arbitrate-state/src/{checkpoint.rs,skillmgr.rs}`

---

## §1 通用持久化不变量

1. **数据根与项目目录解析**：
   - 用户数据根：`SEEK_HOME`（非空时原样采用）`>` `<OS home>/.arbitrate`（`arbitrate_core::paths::{ENV_HOME, ROOT_DIR_NAME, home_from, home, Paths}`）。
   - 项目本地目录：`<canonical_cwd>/.arbitrate`（由 `canonical_project_root` 首次进入项目时解析一次物理路径，解析符号链接与 `..` 并剥离 Windows `\\?\` / `\\?\UNC\` 逐字前缀）。
   - 不读取 XDG 目录；**无** `~/.seek` 或 `.seek` 旧目录回退，不兼容旧 Go 项目数据与记录。
2. **时间编码**：
   - 所有持久化时间字段统一使用 **Unix epoch 秒（`i64`，UTC）**（延续 M0 `pricing`、`types` 与 `opencatalog` 约定）。
   - 导出 Markdown 或 CLI 展示需要人类可读时间时，使用纯 `std` 算法格式化为 RFC 3339，不引入 `chrono` 或 `time`；超出公历 `0000..=9999` 年范围时，展示层回退输出 `Unix seconds: <secs>`（不 panic，磁盘持久化字段仍保持 `i64`）。
3. **权限与原子写原语**：
   - 权限（Unix）：私有持久化目录使用 `0700`，敏感文件使用 `0600`。新创建的路径组件按 `0700` 校准，既有祖先目录保持原权限。Plan 3 的私有目录写入拒绝末级目录链接或末级 `..`，以免改变祖先权限。项目本地标记、项目技能与工作区文件使用普通项目权限策略，工作区恢复的模式规则见 §4。
   - 原子写流程：在目标文件同目录创建排他临时文件 `<filename>.<pid>.<counter>.tmp`（`OpenOptions::new().write(true).create_new(true)`）→ `write_all` → `sync_all` → 关闭句柄 → `rename` 替换目标文件。临时文件名遇到平台名称限制时改用同目录下的短前缀。写入、同步或发布失败时清理未提交的临时文件并返回错误。
   - Windows 替换兼容：`rename` 遇到共享或锁冲突（`std::io::ErrorKind::PermissionDenied` 或系统错误码 `32` / `33`）时执行有界重试。
4. **序列化键序不变量**：
   - Workspace 严禁开启 `serde_json/preserve_order`，保证 `serde_json::Value` 基于 `BTreeMap` 的确定性键序，防止前缀缓存键序漂移。
5. **版本策略（`schema_version: u32 = 1`）与异常处理优先级**：
   - 全部 JSON 与 JSONL 格式独立从 `schema_version: u32 = 1` 起步（`soul.md`、`.arbitrate/project-id` 与 `serve/web.token` 的独立版本/纯文本例外形式见 §3、§7 与 §13）。
   - **Session JSONL 与按行独立 JSONL 的版本位置区分**：
     - **Session JSONL（`<id>.jsonl`）**：`schema_version: 1` **仅存在于 Line 1 Header**；Lines 2..N 消息行继承首行版本，**不重复携带 `schema_version`**。
     - **其余按行独立 schema 的 JSONL**（`memory.jsonl`、`archived.jsonl`、`checkpoints.jsonl`、`checkpoints/index.jsonl`、`.stats.jsonl`、`hooks-audit.jsonl`、`voice-usage.jsonl`）：**每行各自携带 `schema_version: 1`**。
   - **异常处理优先级（通用硬报错 vs 显式域特例）**：
     1. **默认强一致域（hard error）**：强一致文件遇到版本、语法或结构异常一律明确报错。Session 未提交尾段及其余显式特例遵循各自读取规则：
        - **Session JSONL（`<id>.jsonl`）**：`schema_version` **仅在 Line 1 Header 校验**（缺省或非 `1`、JSON 损坏或 `committed_message_count` 越界均 hard error）；**已提交消息行（`0..committed_message_count`）不校验 `schema_version`**，只校验 JSON 语法、消息内容与 DTO 结构合法性（损坏或结构非法均 hard error）；**未提交尾段（`committed_message_count` 之后的完整行或 EOF 截断半行/坏行）**不适用此条统一硬报错，严格按 §2.6 四类读取/恢复行为矩阵差异化处理（例如 `load` 对残尾硬报错、`load_committed_prefix_readonly` 告警越过残尾只读已提交前缀、`open_for_resume` 告警并原子截断重写至已提交前缀、`read_messages_page` 仅跳过 EOF 未完行）。
        - **其余强一致文件**（`manifest.json`、`memory.jsonl`、`archived.jsonl`、`observe-stats.json`、`dream-state.json`、`soul.md`、`checkpoints.jsonl`、`checkpoints/index.jsonl`、`.install.json`、`hooks-audit.jsonl`、`bindings.json`）：缺省 `schema_version`、非 `1` 的版本或损坏 JSON/结构一律 hard error。
        - **恢复意图**（`.archive-txn.json`、`git-checkpoint-pending.json`、`restore-pending.json`、`.<name>.install-pending.json`）：直接从原始 JSON 读取。每个字段均写出且必填，包括允许值为 `null` 的字段。缺键、重复键、额外字段、错误类型、未知版本或不符合业务约束均使恢复失败，保留现场。此规则也适用于 `restore-pending.json` 内的文件状态对象。嵌套的常规 Git 或 File CAS 记录沿用 §4 的记录字段契约。
     2. **遥测统计特例 `.stats.jsonl`（§5.2）与 `voice-usage.jsonl`（§13）**：按行独立携带 `schema_version = 1`；JSON 损坏、`schema_version` 缺失或版本未知、或必填键缺失/为空均按坏行处理。每行跳过、计数并报告一次，继续读取其余合法记录。
     3. **安全信任库特例 `trusted-projects.json`（§6.1，fail-closed 优先）**：文件缺失/未知 `schema_version`（非 `1`）与 JSON 损坏 **同等触发 fail-closed 降级**——明确告警并将项目信任集合降级为**空集合**（绝不隐式信任任何项目，也不阻塞启动或用户级配置；且仅在用户显式执行 `approve`/`reset` 等写命令时才按 `schema_version = 1` 原子重写，不静默覆写未知版本文件）。
     4. **草稿旁路特例 `.distill.json`（§5.3）**：读取或列出草稿时，缺失、损坏或未知版本的旁路元数据降级为默认展示状态。强化草稿时返回明确错误。

---

## §2 Session JSONL（`schema_version = 1`）与单写者提交边界

### 2.1 存储路径与会话 ID 规则

- 目录优先级：`SEEK_SESSIONS_DIR`（非空原样）`>` `<root>/sessions`（`Paths::sessions()`）。
- 数据文件：`<sessions-dir>/<id>.jsonl`。
- 独立稳定锁文件：`<sessions-dir>/<id>.lock`。
- 会话 ID 格式：`YYYYMMDD-HHMMSS-<16 lowercase hex>`（后缀为 8 字节 CSPRNG 随机值）。
- ID 校验：严格拒绝空串、`.`、`..`、`/`、`\` 及任何非规范字符，防止路径穿越。

### 2.2 Line 1 Header JSON 精确字段表

Line 1 为单行 JSON 对象，包含以下 18 个字段：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 未知值 hard error |
| `id` | `String` | 必填，与文件名匹配 | 会话 ID |
| `created_at` | `i64` | 必填 | Unix 秒 |
| `updated_at` | `i64` | 必填 | 最近一次原子提交 Unix 秒 |
| `model` | `String` | 默认 `""` | 最近生效模型 ID |
| `yolo` | `bool` | 默认 `false` | 会话保存的 yolo 标记 |
| `plan` | `bool` | 默认 `false` | 会话保存的 plan 标记 |
| `goal` | `String` | 默认 `""`，序列化时省略空串 | 未完成的交互式 `/goal` 完整条件 |
| `cwd` | `String` | 默认 `""` | 规范化物理工作目录 |
| `system_prompt` | `String` | 默认 `""` | 启动冻结的 system prompt |
| `turns` | `u64` | 默认 `0` | 已提交轮次 |
| `tool_calls` | `u64` | 默认 `0` | 已提交工具调用总数 |
| `usage` | `Usage` | 默认全 0 | `arbitrate_core::types::Usage` 累计值 |
| `cumulative_cost_usd` | `f64` | 默认 `0.0` | 锁定累计成本（含平价调用，经 `Tracker::set_base_locked` 恢复） |
| `committed_message_count` | `usize` | 必填，初始 `0` | 已提交消息前缀条数（`Lines 2..(2 + committed_message_count)`） |
| `parent_id` | `String` | 默认 `""` | `fork()` 来源会话 ID |
| `effort` | `String` | 默认 `""` | 最近生效 effort |
| `tools` | `Vec<String>` | 默认 `[]` | 启动冻结工具名有序列表（`-resume` 变更告警用） |

- 目标条件随会话恢复。交互宿主具备裁判时，即使历史为空也从零计数提交一次原条件。缺少裁判时保留存档，仍可执行 `/goal clear`。目标代次、轮数和计时只存内存。`--no-save` 只更新内存中的条件，`arbitrate goal run` 的条件只用于该次运行。
- 有盘目标头通过持有 [D08 单写者锁](#25-单写者生命周期独占锁数据文件句柄生命周期与写入原语) 的当前 `SessionWriter` 串行原子更新。账本在写入前复核会话身份、账本状态和已提交前缀。启动写入成功后才发起工作。清除写入失败时停止自动运行，报告并保留可重试的存档条件。
- 普通退出保留未完成目标。显式清除、Esc 取消、达成或触限清空当前会话头，Esc 在工作轮排空后完成清除。`/new` 和独立 `/branch` 创建空目标，原父头保留。`/compact` 将条件与摘要一起原子发布到新头，并保留父头。

### 2.3 Lines 2..N Message DTO 精确字段表

Lines 2..N 为每行一条消息记录的 JSON 对象。**注意：消息行不携带 `schema_version`，仅 Line 1 Header 含 `schema_version: 1`。**

| 字段 | 类型 | 必填 / 默认与序列化规则 | 语义 |
|---|---|---|---|
| `role` | `String` | 必填，非空 | 消息角色（`user`/`assistant`/`tool`/`system` 等） |
| `content` | `String` | 默认 `""`，空串可省略（`skip_serializing_if = "String::is_empty"`） | 文本内容 |
| `name` | `String` | 默认 `""`，省略空串 | 工具名/参与者名 |
| `tool_call_id` | `String` | 默认 `""`，省略空串 | `tool` 角色对应的调用 ID |
| `tool_calls` | `Vec<DiskToolCall>` | 默认 `[]`，省略空数组 | assistant 发出的工具调用列表 |
| `images` | `Vec<DiskImageRef>` | 默认 `[]`，省略空数组 | 图片资产引用列表 |
| `files` | `Vec<DiskFileRef>` | 默认 `[]`，省略空数组 | 文件资产/Files API 引用列表 |
| `reasoning_content` | `String` | 默认 `""`，省略空串 | 推理内容 |
| `predicted_next` | `String` | 默认 `""`，省略空串 | `AgentEnd` 后预测的下一步建议 |

### 2.4 消息嵌套 DTO 精确字段表

与 `arbitrate_core::types::{ToolCall, ImagePart, FilePart}` 对齐，且明确剥离瞬态流式索引与内联图片数据 URL：

| DTO | 字段 | 类型 | 必填 / 默认与序列化规则 | 语义 |
|---|---|---|---|---|
| `DiskToolCall` | `id` | `String` | 必填，非空 | 工具调用 ID（**不落盘**流式 `index`，恢复时 `ToolCall::index` 置 `None`） |
| `DiskToolCall` | `kind` | `String` | 默认 `""`，省略空串（典型值 `"function"`） | 调用类型 |
| `DiskToolCall` | `name` | `String` | 必填，非空 | 工具名 |
| `DiskToolCall` | `arguments` | `String` | 默认 `""`，省略空串 | 原始 JSON 参数文本 |
| `DiskImageRef` | `asset` | `String` | 必填，非空 | 本地图片资产相对引用（**不落盘** `ImagePart::url`/base64 data URL） |
| `DiskFileRef` | `asset` | `String` | 默认 `""`，省略空串 | 本地文档资产相对引用（纯远端 `file_id` 时可空） |
| `DiskFileRef` | `file_id` | `String` | 默认 `""`，省略空串 | 远端 Files API 返回的文件 ID |
| `DiskFileRef` | `expires_at` | `i64` | 默认 `0`，`0` 时省略（`0` 表示永不过期或未知） | 远端 `file_id` 过期 Unix 秒 |
| `DiskFileRef` | `purpose` | `String` | 默认 `""`，省略空串 | 远端上传用途 |

### 2.5 单写者生命周期独占锁、数据文件句柄生命周期与写入原语

1. **全生命周期独占锁（`<sessions-dir>/<id>.lock`）**：
   - 持久化会话通过写者句柄 `SessionWriter` 在 **`create()`、`create_committed_at()` 或 `open_for_resume()` 时获取独立稳定锁文件 `<sessions-dir>/<id>.lock`**（Rust 1.90 `std::fs::File::try_lock()`），并持续持锁覆盖整个写者生命周期——跨越所有 `append_message` → `TurnEnd` `save_atomic` → `AgentEnd` `predicted_next` `save_atomic` 直至句柄 drop 或进程退出。
   - **严禁**按单次方法调用临时加解锁，防止两进程在追加与提交之间交替成为写者。
   - **锁错误语义精确区分**：**仅**当 `std::fs::File::try_lock()` 因锁争用返回 `std::fs::TryLockError::WouldBlock` 时，立即返回 `SessionError::Locked`；打开/创建 `<id>.lock` 失败或 `try_lock()` 返回 `TryLockError::Error(io_err)` 等底层 I/O 失败（如权限不足、只读文件系统等）**必须保留原始 `std::io::Error`（映射为 `SessionError::Io`）**，严禁误报为 `SessionError::Locked`。
   - 持锁守卫在 `drop` 时显式解锁，避免 Unix 子进程在 `fork` 与 `exec` 之间短暂继承描述符时延长持锁。进程异常退出由 OS 关闭其描述符。**稳定 `<id>.lock` 文件始终保留**，避免 unlink 造成新旧 inode 锁分裂竞争。
   - **M2.1 批 A 必测用例**：两进程争用测试——进程 A 在 `append_message` 与 `TurnEnd` `save_atomic` 之间持锁期间，进程 B 尝试续作必须被 `SessionError::Locked` 拒绝。
2. **数据文件 `<id>.jsonl` 句柄生命周期（严禁跨 `save_atomic` 复用旧句柄）**：
   - `<id>.lock` 句柄在 `SessionWriter` 生命周期内保持打开不动，但 `<id>.jsonl` 会在 `save_atomic` 时经 `tmp + sync_all + rename` 替换为新 inode（且 Windows 上未关闭的自身写句柄会阻挡 `rename`）。
   - 因此 `SessionWriter` **严禁**跨 `save_atomic` 复用旧的 `<id>.jsonl` 句柄，必须严格二选一实现：
     1. **按次重开（推荐）**：不在 `SessionWriter` 内常驻 `<id>.jsonl` 句柄；每次 `append_message` 按当前路径 `<sessions-dir>/<id>.jsonl` 以 `OpenOptions::new().create(false).append(true)` 重新打开、写入单行 JSON + `\n` + `flush()` 后立即关闭。
     2. **原子替换后重绑**：若缓存数据句柄，则在 `save_atomic` 执行 `rename` 前先关闭旧句柄，并在 `rename` 成功后立即按当前路径以 `append` 模式重新绑定到新文件。
   - **M2.1 批 A 必测多轮端到端用例**：
     「**Turn 1 `append_message` → `save_atomic` → Turn 2 `append_message` → 无锁 `read_messages_page` 立即可见 Turn 2 消息 → Turn 2 `save_atomic` → 释放句柄后重启 `load`/`open_for_resume` 完整恢复两轮消息**」。
3. **写入原语语义（含 `create()` 锁内判重与首次原子发布）**：
   - `create()`：严格按以下顺序执行，消除检查-加锁之间的覆盖竞态（TOCTOU）：
     1. 校验会话 ID 合法性（纯内存规则校验）；
     2. 打开并获取 `<sessions-dir>/<id>.lock` 独占锁并持续持有（仅 `TryLockError::WouldBlock` 锁争用返回 `SessionError::Locked`；打开锁文件或 `TryLockError::Error(io_err)` 等 I/O 失败保留原始错误 `SessionError::Io`）；
     3. **在持锁内**检查 `<sessions-dir>/<id>.jsonl` 是否已存在（若已存在则立即返回 `SessionError::AlreadyExists` 并释放锁，严禁覆写已有会话）；
     4. 仍持锁执行 §1 原子写流程（同目录排他 `.tmp` → 写入完整 Line 1 Header JSON + `\n` [`committed_message_count = 0`] → `sync_all` → `rename` 为 `<sessions-dir>/<id>.jsonl`）完成首次发布，杜绝进程在创建阶段中断后在 `sessions/` 目录留下空文件或半条首行（若崩溃仅留 `.tmp` 孤儿临时文件，不影响 `list`/`latest`/`load`）。
     M2.1 批 A 须使用同一会话 ID 覆盖两类测试：**① 持锁期间第二写者调用 `create()` 被 `SessionError::Locked` 拒绝**；**② 首位创建者发布并释放锁后，再用同一 ID 调用 `create()` 被 `SessionError::AlreadyExists` 拒绝且原有会话字节保持不变**；并验证 `create()` 后无锁 `load`/`load_header` 立即可读完整首行。
   - `Store::create_committed_at()`：适用于预填充子会话（如 `/branch`、`/compact`）的首次完整原子发布入口。复用 D08 的 ID 校验、`<sessions-dir>/<id>.lock` 独占锁、锁内判重与 `SessionWriter::save_atomic_at` 同目录原子替换语义，一次性发布完整 Line 1 Header（含 `committed_message_count = messages.len()` 与 `updated_at`）及全部预置消息，返回后即可直接 `append_message`。若消息校验或原子发布失败，绝不发布空首行 `.jsonl` 且不删除稳定 `<id>.lock` 文件；原有 `create()` 行为与磁盘 JSONL 格式保持 100% 不变。
   - `append_message`：在已持锁的 `SessionWriter` 上向当前路径 `<id>.jsonl` 追加 1 条单行 JSON + `\n` + `flush()`，**不修改** Line 1 的 `committed_message_count`。对于经 `create()` 建盘但内存中已预置消息的会话（如 `fork()` 产出的预填充会话，磁盘首行 `committed_message_count = 0`），必须先执行一次 `save_atomic` 提交预置消息后才允许调用 `append_message`，否则返回 `SessionError::AppendRecoveryRequired`。
   - `save_atomic`：在 `TurnEnd`（更新 `committed_message_count`、`turns`、`tool_calls`、`usage`、`cumulative_cost_usd`、`updated_at`）、`AgentEnd` 后写入非空 `predicted_next`、以及分叉/预填充会话首次提交时，执行 §1 原子写流程重写 `<id>.jsonl`。
4. **托管会话与独立 Transcript 写入分工及保留文件名规则**：
   - **托管会话写入口**：托管会话 `<sessions-dir>/<id>.jsonl` 仅允许由绑定到该 `(id, path)` 的 `SessionWriter`（经 `Store::create()`、`Store::create_committed_at()` 或 `Store::open_for_resume()` 获取 `<id>.lock`）通过 `append_message` / `save_atomic` 改写；`SessionWriter` 不暴露可篡改 `id` 或目标路径的可变借用。
   - **独立 Transcript 写入口（`save_to` / `save_to_at` 与 `load_from`）**：用于向自定义独立路径原子写入与读取会话副本。写入时在目标同目录获取相邻独占锁 `<filename>.lock`，遵循相同的锁争用与 I/O 错误语义，并保留锁文件。写入拒绝以 `.lock` 结尾的路径、带尾随路径分隔符的路径、规范托管会话文件名 `<id>.jsonl` 及其大小写和平台别名。既有目标须为普通文件且硬链接数恰为 `1`。符号链接、Windows 重解析点及多硬链接文件返回 `InvalidDestination`，防止通过别名绕过托管锁。

### 2.6 四类读取 / 恢复行为矩阵

| 入口 | 持锁与生命周期 | 非法首行 / 未知版本 / `committed_message_count` 越界 | 已提交前缀（`0..committed_message_count`）坏行 | 未提交尾段（完整合法消息，末尾可缺 LF） | 未提交尾段（EOF 截断半行 / 坏行） |
|---|---|---|---|---|---|
| `load`（严格只读，供 `session export` / 完整性检查） | 否 | 报错 | 报错 | 明确告警，仅返回已提交前缀 | 报错（不静默置空） |
| `load_committed_prefix_readonly`（无盘续作，供 `--no-save -resume`/`-continue`） | 否（零写入、不清理尾段） | 报错 | 报错 | 明确告警，仅返回已提交前缀 | 明确告警，越过未提交残尾并仅返回已提交前缀（不触碰磁盘） |
| `open_for_resume`（持久化续作） | 是（获取 `<id>.lock` 并持续持有至写者退出） | 报错 | 报错 | 告警并原子截断重写至已提交前缀 | 告警并原子截断重写至已提交前缀 |
| `read_messages_page`（无锁分页） | 否 | 报错 | 报错 | 正常返回进行中完整合法记录，末尾可缺 LF | 仅跳过 EOF 缺 LF 且 JSON 解析因输入结束而未完成的未提交行。完整语法错误或非法消息 DTO 即使缺 LF 也报错 |

- 首行与完整消息记录须整行符合 UTF-8。即使无效字节出现在同版本读取器忽略的扩展字段中，也按所在位置的损坏规则处理。分页对未写完的末行同样拒绝已经确定非法的 UTF-8 序列，但允许最后一个字符仍未写完。
- **最近会话选择规则（`latest_id` / `latest` / `latest_readonly`）**：先按 `list()` 扫描合法 Line 1 Header 并按 `updated_at` 降序（同秒按 `id` 升序）选定最近会话 ID，再由对应入口 `load`、`load_committed_prefix_readonly` 或 `open_for_resume` 处理同一 ID。读取或恢复的错误原样返回，**不静默回退到更旧的会话 ID**。

---

## §3 Memory（`schema_version = 1`）与 Soul（`soul.md`）

### 3.1 `manifest.json`

位置：`<root>/projects/<memory_pid>/memory/manifest.json`（其中 `<memory_pid>` 解析规则见 §7）。

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 未知值 hard error |
| `project_id` | `String` | 必填 | 16 位小写 hex 项目标识 |
| `abs_path` | `String` | 必填 | 最近一次观测到的规范化物理项目路径 |
| `created_at` | `i64` | 必填 | Unix 秒 |
| `updated_at` | `i64` | 必填 | Unix 秒 |

### 3.2 `memory.jsonl` 与 `archived.jsonl`

- 读写单行的硬上限为 **`4 MiB`（`4 * 1024 * 1024` 字节）**。写入按 JSON 序列化后的 UTF-8 字节数检查，计入转义及归档元数据，行末 LF 不计。超限时报错并保留既有文件和内存状态。
- 非法 JSON 或 `schema_version != 1` 明确报错，不静默置空或跳过。
- 每行 JSON 对象字段：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 按行版本号 |
| `name` | `String` | 必填，非空 | 记忆条目唯一键名 |
| `tagline` | `String` | 必填 | 单行摘要 |
| `content` | `String` | 必填 | 完整记忆正文 |
| `tags` | `Vec<String>` | 默认 `[]` | 标签列表 |
| `pinned` | `bool` | 默认 `false` | 置顶免疫 decay-GC 标记 |
| `auto_sourced` | `bool` | 默认 `false` | 是否由自动提炼（distill/observe）产生 |
| `observe_count` | `u64` | 默认 `0` | 观察累计次数 |
| `recall_count` | `u64` | 默认 `0` | 召回累计次数 |
| `created_at` | `i64` | 必填 | 创建时间（Unix 秒） |
| `updated_at` | `i64` | 必填 | 更新时间（Unix 秒） |
| `last_recalled_at` | `i64` | 默认 `0` | 最近召回时间（Unix 秒） |
| `stale_since` | `Option<i64>` | 默认 `None` | 判定陈旧起始 Unix 秒 |
| `archived_at` | `Option<i64>` | 默认 `None` | 归档 Unix 秒（`archived.jsonl` 使用） |
| `archive_reason` | `Option<String>` | 默认 `None` | 归档原因 |

**归档恢复意图 `.archive-txn.json`** 位于同一 `memory/` 目录。

| 字段 | 类型 | 约束 |
|---|---|---|
| `schema_version` | `u32` | 恒为 `1` |
| `active_old_sha` | `Option<String>` | `memory.jsonl` 的原摘要，原文件缺失时显式 `null` |
| `active_new_sha` | `String` | `memory.jsonl` 的新摘要 |
| `history_old_sha` | `Option<String>` | `archived.jsonl` 的原摘要，原文件缺失时显式 `null` |
| `history_new_sha` | `String` | `archived.jsonl` 的新摘要 |

- 摘要为完整文件原始字节的 64 位小写 SHA-256 hex。归档行写出 `archived_at` 和非空 `archive_reason`。
- 持久化打开及写入先取得同目录稳定的 `.write.lock` 独占锁，再按需获取内存锁。显式归档与 GC 先写入并同步 `.archive-active.next` 和 `.archive-history.next`，原子写入意图，再按历史、活动顺序发布数据，最后移除意图。
- 恢复在同一锁内预检两侧。目标匹配新摘要表示该侧已完成。目标匹配原摘要且对应 `.next` 匹配新摘要表示该侧待发布。只有两侧均可确认才继续发布。任一侧不匹配均返回 `RecoveryRequired`，保持意图、目标和待发布文件原样。发布中断保留意图和未发布文件。
- `load_read_only`、`list_projects`、`load_archived` 在已有锁上取得共享锁再检查意图和读取。锁缺失时，在读取前后检查意图并于读取后复查锁，若锁已经出现则持共享锁重读。发现意图时返回 `RecoveryRequired`。只读入口不创建锁或修复数据。

### 3.3 `observe-stats.json`

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 未知值 hard error |
| `sessions_observed` | `u64` | 默认 `0` | 已观察会话计数 |
| `candidates_seen` | `u64` | 默认 `0` | 见到的候选记忆条数 |
| `candidates_saved` | `u64` | 默认 `0` | 实际入库条数 |
| `updated_at` | `i64` | 必填 | 最近更新 Unix 秒 |

### 3.4 `soul.md`

- 位置：`Paths::soul()`（`<root>/soul.md`）。
- 格式：Markdown 文件顶部含 YAML frontmatter，必须包含 `schema_version: 1`；未知或非 `1` 的 `schema_version` 明确报错。
- 正文结构：保留 `## Stable` 与 `## Pending` 章节及用户自定义其他段落；更新写回时不得破坏用户自定义段落，仅按提示词预算（~500 token 上限）管理对应区段。
- 提示词截断按完整 Markdown 列表条目保留或移除内容。加入截断提示时，按实际提示长度检查总预算。

### 3.5 `dream-state.json`

位置为 `<root>/dream-state.json`。

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 未知值 hard error |
| `last_dream_at` | `Option<i64>` | 默认 `None`，空时省略 | 最近运行的 Unix 秒 |
| `sessions_since_dream` | `u64` | 默认 `0` | 最近运行后的会话数 |

---

## §4 Checkpoint（`schema_version = 1`）

- **固定存储目录**：`Paths::session_checkpoint_dir(canonical_cwd, sid)`（即 `<root>/projects/<pid>/sessions/<sid>/`）。
- 处理磁盘路径及 Git 调用前，先按 §2.1 验证会话 ID。Git 和 File CAS 的修改共用 `<root>/projects/<pid>/.checkpoint.lock`，锁文件位于会话清理范围之外。统一先取项目锁，再按需取内部锁。读取发现各自待恢复意图时返回 `RecoveryRequired`，保持只读。
- 两种索引读写均执行每行 `4 MiB` 上限，计算方式同 §3.2。
- **Git 层 `checkpoints.jsonl`**：位于 `<checkpoint-dir>/checkpoints.jsonl`，每行携带 `schema_version: 1`：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 按行版本号 |
| `turn` | `u64` | 必填 | 关联轮次序号 |
| `ref_name` | `String` | 必填 | `refs/arbitrate/checkpoints/<sid>/<turn>` |
| `commit_sha` | `String` | 必填 | 40 或 64 位小写十六进制 Git OID |
| `kind` | `ChangeKind` | 必填 | `arbitrate_state::checkpoint::ChangeKind`（`write` \| `edit` \| `mutating_bash`） |
| `label` | `String` | 默认 `""` | 动作摘要标签 |
| `created_at` | `i64` | 必填 | Unix 秒 |
| `head_before` | `String` | 默认 `""`，空串省略 | 捕获前 HEAD，非空时为 40 或 64 位小写十六进制 OID |
| `branch` | `String` | 默认 `""`，空串省略 | 捕获时分支名 |

**Git 引用恢复意图 `<checkpoint-dir>/git-checkpoint-pending.json`**。

| 字段 | 类型 | 约束 |
|---|---|---|
| `schema_version` | `u32` | 恒为 `1` |
| `op` | 枚举字符串 | `"create"` 或 `"prune"` |
| `ref_name` | `String` | 等于该记录的引用名 |
| `old_oid` | `Option<String>` | 创建时显式 `null`，删除时等于 `record.commit_sha` |
| `new_oid` | `Option<String>` | 创建时等于 `record.commit_sha`，删除时显式 `null` |
| `record` | Git 检查点记录 | 遵循上表 |

持项目锁先写意图，再按期望旧值条件变更引用并原子更新索引。恢复时若引用已达到期望状态，按需补齐索引并清除意图。引用和索引均处于前态时清除意图，允许重试。其他情况返回 `RecoveryRequired` 并保留现场。离线列表与 Git 恢复预览发现意图时直接报告，保持 Git 零调用。预览只读取已有项目锁，并关闭 Git 的可选索引刷新。File CAS 清理保留 Git 引用、记录和意图。

Git 引用查询匹配完整引用名并拒绝符号引用。`git update-ref` 使用 `--no-deref` 和期望旧 OID，保证写入和删除操作只作用于检查点引用本身。

- **File CAS 层 `checkpoints/index.jsonl`**：位于 `<checkpoint-dir>/checkpoints/index.jsonl`，每行携带 `schema_version: 1`：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 按行版本号 |
| `seq` | `u64` | 必填 | 正值，按行严格递增 |
| `path` | `String` | 必填 | 规范化文件路径 |
| `before_sha` | `String` | 必填 | 修改前内容 SHA-256 hex（文件不存在时为 `ZeroSHA = "0"`） |
| `after_sha` | `String` | 必填 | 后态 SHA-256 hex，缺失文件用 `ZeroSHA = "0"`，仅未完成的原始捕获行（含取消行）允许显式空串 |
| `binary` | `bool` | 默认 `false` | 是否二进制文件 |
| `created_at` | `i64` | 必填 | Unix 秒 |
| `kind` | 枚举字符串 | 默认 `"edit"` | `"create"`、`"edit"`、`"undo"` 或 `"redo"` |
| `undo_of` | `Option<u64>` | 默认 `None`，空时省略 | 审计行引用的较早、同路径原始事件序号 |
| `tool` | `String` | 默认 `""`，空串省略 | 工具名 |
| `tool_call_id` | `String` | 默认 `""`，空串省略 | 工具调用标识 |
| `cancelled` | `bool` | 默认 `false` | 取消的捕获不改变历史 |
| `before_mode` | `Option<u32>` | 默认 `None`，空时省略 | Unix 前态权限 |
| `after_mode` | `Option<u32>` | 默认 `None`，空时省略 | Unix 后态权限 |

- **CAS 常量与 Blob 路径**：
  - `ZeroSHA = "0"`：精确表示目标文件在该状态点不存在。
  - Blob 存储路径：`<checkpoint-dir>/checkpoints/blobs/sha256/<aa>/<bb>/<rest>`（其中 `<aa>` 为 64 位 SHA-256 hex 第 0..2 字符，`<bb>` 为第 2..4 字符，`<rest>` 为第 4..64 字符）。

- 捕获先发布带空 `after_sha` 的原始记录，再由同一持锁句柄完成或取消。丢弃句柄或退出进程会保留未完成记录。重开同一会话后，该路径的新捕获和 undo/redo 返回 `MissingAfterSha`，其他路径仍可定向恢复。普通会话清理成功时移除 File CAS 历史，`keep_on_exit` 保留历史和屏障。缺少任一摘要键属于索引损坏。
- 对已有普通文件，捕获使用经身份校验的物理路径。同一文件经大小写别名访问时，也会检查旧索引中能验证为同一物理路径的未完成记录。
- 工具在已验证文件内原地写入时，完成捕获仍核对原文件身份和预期后态字节。首次创建或原子替换由 `CheckpointManager::write_snapshot_atomic` 使用同一待完成句柄发布，句柄记录临时文件改名前的身份以核实真正发布的文件。Plan 5 的工具适配器在写入授权后使用该入口，继续沿用 M2.0 的 `Snapshotter` 签名。
- 回放按序应用审计行。同路径的已撤销事件遇到一次新完成的捕获后永久废弃，仍保留供查询。取消记录不截断 redo。指定路径的 undo 或 redo 先验证目标，再协调待恢复意图。执行恢复前检查预期内容及 blob 完整性。Unix 覆盖文件保留其当前权限，重建文件使用对应快照模式，缺省用 `0o644` 并应用 umask。

**File CAS 恢复意图 `<checkpoint-dir>/checkpoints/restore-pending.json`**。

| 字段 | 类型 | 约束 |
|---|---|---|
| `schema_version` | `u32` | 恒为 `1` |
| `target_seq` | `u64` | 原始事件序号，等于审计行的 `undo_of` |
| `audit_event` | File CAS 记录 | 遵循上表 |
| `before_state` | 文件状态 | 操作前实际存在性、摘要和权限 |
| `after_state` | 文件状态 | 对应历史方向的预期存在性、摘要和生效权限 |

| 文件状态字段 | 类型 | 约束 |
|---|---|---|
| `exists` | `bool` | 是否存在普通文件 |
| `sha256` | `Option<String>` | 文件存在时为 64 位小写 SHA-256 hex，缺失时显式 `null` |
| `mode` | `Option<u32>` | Unix 存在文件的实际或预期权限，其余显式 `null` |

每一步持项目锁校验前态后写意图，再修改工作区并原子发布审计，最后清除意图。若重新校验确认在修改工作区前已拒绝执行，则清除本次未发布操作的意图，避免把外部变化登记为本次审计。发布状态不确定时保留意图。恢复在补写或清除意图前验证下列条件。

- `target_seq` 指向较早、已完成、未取消的非二进制原始事件，路径等于审计行路径。审计方向须符合该事件在审计之前的回放状态，同路径须无未完成屏障。
- 审计序号等于该审计之前最后一个序号加一。已发布的审计须逐字段等于索引末行。同序号但内容不同，或审计后仍有其他索引行，均视为冲突。
- 审计行的前后摘要和权限分别等于意图的两侧状态。不存在的文件在审计行中用 `ZeroSHA = "0"` 表示，且省略权限。Undo 的结束摘要须匹配原始前态，Redo 匹配原始后态。即使使用 `force`，意图也记录操作前实际观测的开始状态。
- Unix 覆盖的结束权限等于实际开始权限，重建时等于对应快照权限。缺少历史权限时，结束权限仅可包含 `0o644` 中的位。写意图前从已准备的临时文件读取应用 umask 后的实际权限，恢复时按该记录比较磁盘状态。

工作区已达到结束状态时补发缺失审计一次，再清除意图。审计尚未发布且工作区仍处于开始状态时清除意图，允许重试。两态相同按已达到结束状态处理。状态或历史冲突返回 `RecoveryRequired`，保留意图、工作区、索引和 blob。此时会话收尾同样保留 File CAS 目录。

---

## §5 Skill（`schema_version = 1`）

### 5.1 `.install.json` 与私有暂存边界

- 位置：用户级 skill 安装目录下 `<skill-dir>/.install.json`。
- 约束：
  - `--project` 安装到项目内时**不写** `.install.json`。
  - `skill_fetch` 暂存使用会话私有 `stage_id` 与内容摘要核验，**不暴露裸暂存路径给外部契约**。
  - 来源包逻辑根下任何 ASCII 大小写形式的 `.install.json` 都是保留名，包含普通文件、目录和链接。用户级 sidecar 由已校验的暂存提交生成。
  - tar 与 tar.gz 导入最多接受 1024 个归档条目和 32 MiB 条目内容。跳过的条目以及 PAX、GNU 扩展记录也计入，归档头、块对齐与结尾填充单独计入有界输入长度。
- 精确字段：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 未知值 hard error |
| `name` | `String` | 必填 | Skill 名称，符合 `^[a-z][a-z0-9-]*$` |
| `source_type` | `String` | 必填（`"local"` \| `"git"` \| `"https"`） | 安装来源类型 |
| `source` | `String` | 必填，非空 | 来源路径或 URL，本地来源为绝对路径 |
| `subpath` | `Option<String>` | 默认 `None` | Git 子路径 |
| `resolved_commit` | `Option<String>` | 默认 `None` | 已解析 Git 提交 SHA |
| `sha256` | `Option<String>` | 默认 `None` | 用户显式固定的归档 SHA-256 摘要 |
| `installed_at` | `i64` | 必填 | 首次安装 Unix 秒 |
| `updated_at` | `i64` | 必填 | 最近更新 Unix 秒 |

**安装发布意图 `<target-parent>/.<name>.install-pending.json`**。

| 字段 | 类型 | 约束 |
|---|---|---|
| `schema_version` | `u32` | 恒为 `1` |
| `name` | `String` | 合法技能名，与意图文件及当前持锁目标名逐字相等 |
| `token` | `String` | 系统随机源生成的 32 位 ASCII 小写十六进制字符串 |

- 安装、更新和卸载使用规范化的物理父目录及稳定锁 `.<name>.install.lock`。同名目录包与单文件共用锁。取得锁后先协调意图，再检查目标，持锁直到发布、回滚或卸载完成。更新在拉取前验证 sidecar 名称与请求名相等，保留 `installed_at`。
- 写入意图后，在同一父目录准备 `.<name>.new.<token>`。有旧目标的强制安装先把旧目标移至 `.<name>.bak.<token>`。new 改名为最终目标即提交，随后清除备份和意图。发布失败时尝试恢复旧目标并保留原暂存，回滚失败则保留备份和意图。已提交后的清理失败作为告警返回。
- 恢复只处理意图派生的兄弟条目。备份存在且目标缺失时恢复旧目标。备份和目标均存在且 new 已不存在时，保留已发布目标并清除备份。若目标、备份与 new 同时存在，则无法确认发布状态，返回 `RecoveryRequired` 并保留三者和意图。确认可恢复后再清除未发布的 new 和意图。意图非法、目标不可确认或恢复失败时返回 `RecoveryRequired`。批量更新也从遗留意图文件名发现候选，单项失败后继续处理其他技能。

### 5.2 `.stats.jsonl`

- 位置：`Paths::user_skill_stats()`（`<root>/skills/.stats.jsonl`）。
- 读取跳过空白行。按 §1.5，坏行各计一次损坏和告警，继续处理其余记录。写入先拒绝非 v1 记录及空技能名，再使用同目录 `.stats.jsonl.lock` 序列化追加。
- 每行精确字段：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 按行版本号 |
| `ts` | `i64` | 必填 | 事件 Unix 秒 |
| `skill` | `String` | 必填，非空 | Skill 名称。`provider=distill-auto` 的 L0/L1 会话级事件用 `(session)`，缺名的 shape 拒绝用 `(unnamed)`，其余记录候选名。提炼事件只计入漏斗，排除于调用量和闲置统计之外 |
| `session_id` | `String` | 默认 `""`，空串省略 | 会话 ID |
| `project_id` | `String` | 默认 `""`，空串省略 | 项目 ID |
| `model` | `String` | 默认 `""`，空串省略 | 模型 ID |
| `provider` | `String` | 默认 `""`，空串省略 | Provider 标识 |
| `stage` | `String` | 默认 `""`，空串省略 | 使用阶段 |
| `verdict` | `String` | 默认 `""`，空串省略 | 评估结论 |

### 5.3 `.distill.json` 草稿旁路元数据

位置为 `<root>/skills/.drafts/<name>/.distill.json`。

| 字段 | 类型 | 必填 / 默认 |
|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` |
| `created_at` | `i64` | 必填，Unix 秒 |
| `updated_at` | `i64` | 必填，Unix 秒 |
| `status` | `String` | 默认 `""` |
| `recurrence` | `u64` | 默认 `0` |
| `suggested_scope` | `String` | 默认 `""` |
| `sources` | 对象数组 | 默认 `[]`，空时省略。每项 `session_id`、`project_id` 默认 `""` 并省略空串，`at` 默认 `0`（Unix 秒） |
| `evidence` | 字符串数组 | 默认 `[]`，空时省略 |
| `filter_trace` | 对象数组 | 默认 `[]`，空时省略。每项 `stage`、`verdict` 必填，`reason` 默认 `""` 并省略空串 |
| `generator` | 可空对象 | 默认 `None`，空时省略。`model`、`prompt_rev` 默认 `""` 并省略空串 |

`list_all_drafts`、`list_drafts` 和 `read_draft` 遇到缺失、损坏或未知版本的旁路元数据时，仍让草稿可见、可删除，展示 `status = "(no sidecar)"`、`suggested_scope = "project"`。`strengthen_draft` 对这些情况返回明确错误。

---

## §6 Hooks 与 MCP 项目信任库（`schema_version = 1`）

### 6.1 `trusted-projects.json`

- 位置：`Paths::trusted_projects_json()`（`<root>/trusted-projects.json`）。
- 顶层结构：`{ schema_version: u32 (恒为 1), entries: BTreeMap<String, TrustRecord> }`。
- 键格式：资源域前缀 + 规范化物理项目路径：
  - Hooks 配置：`hooks:<canonical_project_path>`（对应 `<project>/.arbitrate/hooks.toml`）
  - MCP 配置：`mcp:<canonical_project_path>`（对应 `<project>/.arbitrate/mcp.json`）
- `TrustRecord` 精确字段：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `scope` | `String` | 必填（`"hooks"` \| `"mcp"`） | 信任资源域 |
| `project_path` | `String` | 必填 | 规范化物理项目路径 |
| `sha256` | `String` | 必填 | 已授权配置文件字节的 SHA-256 hex |
| `approved_at` | `i64` | 必填 | 授权时间（Unix 秒） |

- **单缓冲区不变量（防 TOCTOU）**：
  - 校验项目级 `hooks.toml` 或 `mcp.json` 时，必须**一次读取配置文件全部字节至内存**，对**同一内存缓冲区**计算 SHA-256 并与 `TrustRecord.sha256` 比对，校验通过后**将同一缓冲区交由 TOML/JSON 解析器消费**；**严禁**校验后再从磁盘重读一次。
- **损坏与版本异常降级策略（§1.5 安全特例 — fail-closed 优先）**：
  - `trusted-projects.json` 发生 JSON 损坏、无法解析，或**缺失 / 非 `1` 的未知 `schema_version`** 时，同等触发 fail-closed 降级：明确输出告警并将项目信任集合降级为空集合，**绝不隐式信任**任何项目配置，也不阻塞进程启动或用户级配置；且仅在用户后续显式执行 `approve`/`reset` 等写命令时才按 `schema_version = 1` 原子重写，不静默覆写未知版本文件。

### 6.2 `hooks-audit.jsonl`

- 位置：`Paths::hooks_audit_log()`（`<root>/hooks-audit.jsonl`）。
- 每行携带 `schema_version: 1`：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 按行版本号 |
| `ts` | `i64` | 必填 | 审计时间（Unix 秒） |
| `session_id` | `String` | 必填 | 会话 ID |
| `event` | `String` | 必填 | 触发 hook 事件名 |
| `hook` | `String` | 必填 | Hook 名称/标识 |
| `tool` | `String` | 默认 `""` | 关联工具名 |
| `exit_code` | `i32` | 必填 | Hook 进程退出码 |
| `denied` | `bool` | 必填 | 是否拒绝执行 |
| `duration_ms` | `u64` | 必填 | 执行耗时（毫秒） |
| `reason` | `String` | 默认 `""` | 拒绝或状态说明 |
| `injected_bytes` | `Option<usize>` | 默认 `None` | 注入上下文的字节数 |

---

## §7 跨域项目身份与项目移动矩阵

### 7.1 `.arbitrate/project-id`

- 位置：`<canonical_cwd>/.arbitrate/project-id`。
- 格式：独立纯文本 v1 标记，精确格式为 **`16 位小写 hex + "\n"`**（共 17 字节，仅兼容 Rust 创建）。

### 7.2 跨域项目移动矩阵

| 存储域 | 身份键来源 | 目录移动（重命名/迁移工作区）后行为 |
|---|---|---|
| `memory`（`manifest.json` / `memory.jsonl` / `archived.jsonl` / `observe-stats.json`） | 优先读取 `<canonical_cwd>/.arbitrate/project-id`；不存在时回退 `project_id(canonical_cwd)` 并在写路径下生成标记 | **记忆随目录移动**：通过 `.arbitrate/project-id` 命中原记忆目录，并在持久化写操作时将 `manifest.json.abs_path` 更新为新规范化路径 |
| `assets` / `plans` / `checkpoints` / `subagents_index` | 锚定 `arbitrate_core::paths::project_id(canonical_cwd)`（逐字节 SHA-256 前 8 字节） | 移动后进入新路径 `<pid>` 命名空间，与旧路径隔离 |
| `hooks` & `mcp` 项目信任记录（`trusted-projects.json`） | 键为 `"hooks:<canonical_project_path>"` 与 `"mcp:<canonical_project_path>"` | 移动后不再匹配旧路径信任条目，**强制重新信任**，绝不继承旧路径授权 |
| 全局 `sessions/`（`<sessions-dir>/<id>.jsonl`） | 会话 ID 自包含全局存储 | 移动后仍可通过 `-resume <id>` 恢复对话历史；原路径下不再可达的本地资产由 `resolve_images` / `resolve_files`（及 `resolve_files_owned`）执行 never-error 降级注记 |

---

## §8 Plan Markdown 快照

- 位置：`Paths::project_plans(canonical_cwd).join(format!("{slug}.md"))`（即 `<root>/projects/<pid>/plans/<slug>.md`）。
- 文件头部（YAML frontmatter）必须包含：
  - `schema_version: 1`
  - `session_id`: 关联会话 ID
  - `created_at`: Unix epoch 秒（`i64`，UTC）
  - `source: "propose"`
- **权威性边界**：Plan Markdown 快照仅作人类可读归档；任何会话恢复（`-resume`/`-continue`）与计划步骤状态重建均以已提交会话 transcript 为唯一权威来源。

---

## §9 `--no-save` 自动写入禁令矩阵与 Linux musl CI 演进计划

### 9.1 `--no-save` 自动写入禁令矩阵

启用 `--no-save`（CLI `-no-save`）时，程序必须保证以下持久化目标的零自动落盘语义：

| 持久化目标 | `--no-save` 行为 | 允许的只读 / 内存操作 |
|---|---|---|
| `sessions/` 与 `SEEK_SESSIONS_DIR` | 禁止创建/追加/重写任何 `.jsonl` 或 `.lock` | 内存生成稳定会话 ID（供 OpenCode `x-opencode-session`）；`-resume`/`-continue` 走 `load_committed_prefix_readonly`（告警并越过未提交残尾，零磁盘写入） |
| `memory`（`manifest.json`/`memory.jsonl`/`.arbitrate/project-id`/`observe-stats.json`） | 禁止注册 `memory_*` 工具、禁止 GC 与统计写盘 | 允许只读 `LoadReadOnly` 构建提示 |
| `plans/` 快照、`skillstats`、无会话 `checkpoint` | 禁止写盘 | — |
| `<project-dir>/assets/` | 禁止落盘图片/文档资产 | 附件走内存态或行内降解注记 |
| `trusted-projects.json` & `hooks-audit.jsonl` | 禁止写盘（不弹窗授权、不追加审计） | 只读查询既有授权 |
| `opencode-catalog.json` | `Catalogue::refresh` 传 `cache_path = None` | 仅在内存中发布新快照 |
| 工作树（M4） | 跳过启动救援与孤儿回收，不自动创建管理目录、锁、引用或记录 | 只读列表可用，明确获批的创建和退出按 D11 独立执行 |
| 子代理（M4） | 不开放 `agent` 工具，启动时严格跳过孤儿协调与通知回填，不写 `subagents.jsonl`、`.lock` 或子转录 | 只读加载自定义代理定义与 `/agents types` 可用；`/agents` 提示不可用 |
| 定时调度与唤醒（M4 Plan 5–6） | `Store::list` 缺文件/缺锁零写盘；`schedule_wakeup` 在 `PlanAnalyze` 或参数失败时零写盘；宿主在 `--no-save` 下跳过启动 tick 且不注册 `schedule_wakeup` | 只读列举已有 `jobs.jsonl` 不建目录或 `.lock` |
| 显式获批工具（如 `-yolo` 下 `write`/`edit`/`bash`）与已信任 hook 自身外部副作用 | 按各自权限/信任契约独立处理，不属产品自动持久化 | — |

### 9.2 M2.4 / M2.5 Linux musl CI 演进计划

- **M2.0–M2.3 阶段**：维持 `.github/workflows/ci.yml` 的 `cargo check --workspace --locked --target x86_64-unknown-linux-musl` 交叉编译门禁。
- **M2.4 / M2.5 阶段**（交付首个可用 `arbitrate` CLI 二进制时）：升级 musl CI 门禁为完整链接与静态性验证：
  1. 执行 `cargo build --bin arbitrate --locked --target x86_64-unknown-linux-musl`；
  2. 校验生成的 ELF 产物不包含 `PT_INTERP` 段、动态段不包含 `DT_NEEDED` 依赖（确保纯静态单二进制）；
  3. 直接运行 musl 产物执行 `-version` 冒烟检查并断言零退出码与版本输出。

## §10 工作树归属与回收（M4 Plan 1）

`Paths::project_worktrees` 指向项目域的 `worktrees/`。每棵树使用 UTC 时间和六位小写十六进制后缀组成的 `YYYYMMDD-HHMMSS-xxxxxx`。在同级 `.management/` 内按 §1 原子写入 `<id>.json`，工作树内不写管理标记。

| 字段 | 约束 |
| --- | --- |
| `schema_version`、`id` | 版本 1，ID 与文件名一致 |
| `project`、`common` | 项目与 Git 公共目录的规范绝对路径 |
| `branch`、`automatic` | 创建分支和自动命名标记，只有自动分支才允许孤儿回收时删除 |
| `base`、`pinned` | 初始提交 OID 及是否成功创建 `refs/arbitrate/worktrees/<id>` |
| `exiting` | 显式退出清理已开始。重启回收仅在树与登记均已消失后补删匹配引用，保留分支 |

活动期独占 `.management/<id>.lock`。keep 释放租约但保留记录，完成移除和引用收尾后删除 JSON。缺失、损坏、版本不支持或仓库身份不符时，磁盘列举仍以 Git 登记为准，禁止据此删除。锁文件按 D08 常驻，释放时显式解锁。

丢弃前用 `refs/arbitrate/discarded/<UTC 时间>-<16 位小写十六进制>` 固定可恢复对象。状态根的 `worktree-locks/<规范公共目录 SHA-256>.lock` 在救援期间共享持有，回收用非阻塞独占锁。救援默认保留 48 小时，孤儿默认满 168 小时才检查。显式丢弃和普通移除沿用 Git 默认忽略规则，ignored 文件不在救援范围内。

## §11 代理定义与子会话（M4 Plan 2–3）

`arbitrate agents` 读取项目 `.arbitrate/agents/*.md`、用户根 `agents/*.md`、Rust config 的 agents 覆盖和内置定义，同名取最先命中者。定义文件是 Markdown 与 frontmatter，不附加内部版本。只有 agentsmgr 发布或移除文件。项目创建须显式 `--project`，remove 仅操作用户定义。

子记录锚定启动项目的状态目录 `projects/<pid>/`，不随工作树或 `SEEK_SESSIONS_DIR` 重定位。父、子 SID 使用 §2 的校验规则。`--no-save` 可只读加载定义（支持 `/agents types`），不开放 `agent` 工具，启动时严格跳过孤儿协调与通知回填，不写索引、锁或子转录。

- `subagents.jsonl` 每行有 `schema_version = 1`、`sub_sid`、UTC Unix 秒 `ts` 和 `event`：
  - `started` 保存 `parent_sid`、`parent_turn`、`type`、`description`、可选 `worktree_path`，以及可选 `background: bool`（`false` 时省略、反序列化默认 `false`）与 `resumed_from: Option<String>`（`None` 时省略；非空时必须通过 `session::validate_id` 且 `!= sub_sid`）。
  - `completed` 保存 `tokens`（`prompt`、`completion`、`cache_hit`）；`failed` 保存 `reason`；`killed`、`orphaned`、`promoted` 无附加负载；`notified` 标记后台通知已投递（反序列化容忍可选 `parent_turn` 字段且折叠时绝不改写 `Subagent.parent_turn`）。索引不存提示或摘要。
- 按项目持有常驻相邻锁 `subagents.jsonl.lock` 追加，LF 为提交边界。读取跳过坏行，报告无版本或版本不支持的记录，禁止跨版本续写。`notified` 在终态门禁之前处理（无论当前为 `Active` 或终态，均仅置 `Subagent.notified = true`、不改 `status`/`ended_at` 且不触发增量推送）。有效起点接受一次，合法终态迁移仅允许 `Active -> <任意终态>` 与 `Completed -> Promoted`（后者保留原 `tokens`），无起点终态与其他终态冲突不覆盖首次终态并报告诊断。
- **D08 并行存活边界与旧父锁暂持**：`Store::probe_session_lock(id)` 先验 ID，再经 `open_private_regular` 只读打开 `<sessions-dir>/<id>.lock`（绝不创建 `.lock`，拒绝符号链接/重解析点/目录/FIFO/多硬链接），缺失返 `Inactive`，常规文件调用 `File::try_lock_shared()`（`WouldBlock` → `Alive`，获锁后立即 `unlock()` → `Inactive`，其他异常 → `Error`）。`SubagentStore::reconcile_orphans` 按唯一 `parent_sid` 缓存探针结果：本进程自有 `own_parent_sid` 短路直接标 `orphaned`，其余仅 `Inactive` 追加 `orphaned`，`Alive` 与 `Error` 保守跳过（后者记入诊断）。启动协调在项目索引写锁内复核候选仍为 `Active`，再批量追加，避免多个进程重复标记。等待锁约 1 秒仍未获得则返回诊断，不阻塞本次启动，后续启动可重试。`/compact` 与 `/branch` 在清理旧检查点后通过 `SessionWriter::into_lock()` 将旧父锁交由子代理管理器暂持，直至该旧父会话下全部活跃后台子代理终态写盘完毕后释放。
- **增量跟踪 `Follower`**：位于 `arbitrate-state::subagents`（纯 `std::fs`，零 `tokio`/网络，与 `Manager` 解耦供 M5 SSE 复用）。构造与轮询均经 `open_private_regular` 读取完整 `\n` 结尾的 v1 行：构造期单句柄静默预填 `by_sid` 并仅推进完整行偏移（不跳过末尾半行）；轮询期遇截断（`file_len < offset`）清空重置并重放，仅对新 `started` 与合法终态迁移产出 `FollowPush`，跳过 `notified`/重复起点/非 v1/坏行，且非常规文件或打开失败不改 `offset`。
- `sessions/<parent_sid>/subagents/<sub_sid>/transcript.jsonl` 在成功时以独立相邻锁首次原子发布，禁止覆盖。沿用 §2 的 v1 头和消息行。`last_assistant` 核对版本与子 SID，只从已提交范围读取最后非空 assistant 内容。仅 `Completed` 可续作，未提交成功终态的残留转录不得恢复。续作经 `load_transcript` 校验父子 ID、祖先目录边界与 `open_private_regular` 后严格解码（校验 v1 头、`header.id == sub_sid`，拒绝已提交前缀错误与损坏尾行；仅含头允许空消息），并仅在内存中执行 `Session::repair()` 修补尾部未配对 `tool_calls`/空工具结果（零写盘）。子历史不写回父历史；续作生成新子 ID 与全新 `Tracker`，绝不重复计入旧转录成本。父累计通过 `Tracker::cumulative_with_cost()` 原子配对读取，恢复时只载入已锁定的父基线。

## §12 定时调度与运行记录（M4 Plan 5）

`Paths::cron_dir` 指向 `~/.arbitrate/cron/`（受 `SEEK_HOME` 覆盖），目录权限按 §1 懒建为 `0700`，内部持久化文件 `jobs.jsonl` 与 `runs/<run_id>.jsonl` 统一使用 Rust 自有 `schema_version = 1`、UTC `i64` Unix 秒及 `0600` 权限，绝不发现、读取或迁移 `~/.seek/cron/`。

- **`jobs.jsonl`**：每行一条 `schema_version = 1` 的 `Job` JSON 对象，字段包含 `name`（严格匹配 `^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`）、`schedule`（`@hourly`/`@daily`/`@midnight`/`@weekly`/`@every <dur>` 或纯 `std` UTC 5 字段 cron，`@every` 最小 60s 且拒绝非整秒亚秒余数）、`prompt`、可选 `project_root`、`created_at`、可选 `next_run_at`/`last_run_at`/`last_run_id`/`last_error`、`last_status`（`scheduled`/`completed`/`failed`/`killed`）、`max_runs`/`run_count`、`yolo`、`notify`（`always`/`on_failure`/`never`）、`autopilot`、`goal`。
  - 写路径经进程内 `RwLock` 写锁 + 常驻相邻阻塞锁 `jobs.jsonl.lock` 串行化，并通过 `write_atomic_0600` 原子替换；读路径取进程内读锁，仅在 `jobs.jsonl` 与 `jobs.jsonl.lock` 均已存在时经非跟随只读句柄持 `File::lock_shared()`，缺文件或无锁时零建目录、零建锁（遵守 `D10`）。
  - 严格损坏门禁：任一非空行 JSON 损坏、缺少或非 `1` 的 `schema_version`、非法 `name`/`schedule` 或重复 `name` 均直接返回 `RoutineError::CorruptStore { line, reason }`，绝不静默跳过并在后续重写时丢失任务。
  - `create(force = true)` 采用新周期的 `next_run_at`，同时保留历史 `created_at`/`run_count`/`last_run_*`/`last_status`/`last_error`；`mark_run` 在 `max_runs > 0 && run_count >= max_runs` 时自动移除任务。
- **三类常驻文件锁（遵守 `D08`）**：
  - `cron/jobs.jsonl.lock`：`Store` 读-改-写跨进程互斥锁；
  - `cron/tick.lock`：全局 `tick` 非阻塞互斥锁（冲突静默跳过）；
  - `cron/runs/<job>.lock`：单任务非阻塞防重入锁（冲突静默跳过且不调用 `mark_run`、`run_one` 绕过 `tick.lock` 仅占单任务锁）。
  - 锁文件跨运行常驻不删除；Unix 经 `O_NOFOLLOW` + `is_file()` + `fchmod 0600` 拒绝符号链接/目录，Windows 经纯 `std` `FILE_FLAG_OPEN_REPARSE_POINT`（`0x0020_0000`）+ `FILE_ATTRIBUTE_REPARSE_POINT`（`0x0400`）校验拒绝重解析点与目录。
- **`runs/<run_id>.jsonl`**：`run_id` 为 `YYYYMMDD-HHMMSS-<16 小写 hex>`，以 `create_new` + `0600` 独占创建；首行为 `schema_version = 1` 头记录（`run_id`/`job_name`/`started_at`/`project_root?`/`command`/`yolo?`），后续为互斥串行追加的单行事件（`stdout`/`stderr`/`completed`/`failed`/`killed`，均带 `ts: i64`）。GC 双轴清理（默认 `100` 条 / `30` 天）严格仅删 `.jsonl` 普通文件，绝不触碰同目录 `<job>.lock`。
- **公开外部文件契约（不附加 `schema_version`）**：
  - `cron/triggers/<id>.json`：字段 `trigger_id`、`prompt`、可选 `created_at`（完整 RFC 3339 `YYYY-MM-DD[T|t| ]HH:MM:SS[.frac](Z|z|±HH:MM)`）、可选 `project_root`、`ttl_minutes`（0 = 无 TTL）。受 `1s` 静置期保护（`mtime > now` 或年龄 `< 1s` 静默跳过）；坏 JSON / 缺必填 / 非法 `created_at` 隔离移入 `triggers/.malformed/`（默认 GC `20` 条 / `14` 天，仅删 `.json`）；合法触发以内存临时 `trigger-<id>` 运行且永不写入 `jobs.jsonl`，消费后无论成败删除原文件。
  - `cron/env`：opt-in dotenv 覆盖文件（缺失非致命、语法/权限错误致命），与宿主环境经跨平台去重 `merge_env`（Unix 精确键、Windows ASCII 大小写不敏感）合并后直接注入受控子 `arbitrate` 进程（有意不经 `childenv` 清洗），所有默认子进程参数均显式前置/携带 `--no-cron-tick` 防递归。
- **`schedule_wakeup` 工具策略边界**：实现为非只读工具（`is_read_only() == false`），`plan_analyze_check` 与 `execute` 均在 `Workflow::PlanAnalyze` 返回 `PermissionDenied`（零写盘）；延迟限定 `60..=86400` 秒、提示上限 `32 KiB`，成功后以 `max_runs = 1` 写入 `jobs.jsonl` 并返回 `[schedule: waking at <RFC3339>] (job wakeup-...)`。Plan 6 在有盘会话且调度 Store 可用时通过 `DynamicSessionSlots.wakeup` 注册。装配只检查路径及状态文件，无需预建目录或锁。`--no-save` 或 Store 不可用时该工具缺席。子会话须同时满足子级有盘、父级已开放及有效工具交集。四个保留名守卫继续按 [D15](DECISIONS.md) 生效。
- **推送配置**：复用 Rust `config.json` 的 `push_webhooks`（普通目标使用 `url`，`format` 和 `events` 可省略，模板和飞书应用字段按格式选择）及 `session_notify_seconds`（缺省 60，非正数关闭交互通知）。飞书 token 仅在进程内缓存。配置写入与敏感字段权限沿用现有配置契约。

## §13 远程控制面存储（M5）

`Paths::serve_dir` 指向 `~/.arbitrate/serve/`（受 `SEEK_HOME` 覆盖），目录权限按 §1 懒建为 `0700`，绝不发现、读取或迁移 `~/.seek/serve/`。

- **`bindings.json`**（`Paths::serve_bindings()`，归入 §1.5 第 1 类强一致文件）：
  - 单个 JSON 对象：`{ "schema_version": 1, "bindings": [ { "conv_id": "<frontend>:<native>", "project_abs_path": "...", "session_id"?: "...", "yolo"?: bool, "updated_at": i64 } ] }`。
  - `updated_at` 为 UTC Unix 秒 `i64`；`session_id` 默认 `""`（序列化省略空串）；`yolo` 默认 `false`（序列化省略 `false`）。
  - 进程内互斥锁保护，变更通过原子写 `0600`（`tmp + sync + rename`）提交；文件缺失视为空表（零建目录、零写盘）。
  - `schema_version` 缺失或非 `1`、损坏 JSON、空 `project_abs_path`、非法或重复 `conv_id` 一律 hard error（`D09`），禁止静默覆写丢绑定。
- **`voice-usage.jsonl`**（`Paths::serve_voice_usage()`，归入 §1.5 第 2 类遥测统计特例）：
  - 每行独立 JSON 对象：`{ "schema_version": 1, "ts": i64, "conv": "<frontend>:<native>", "billable_chars": u64, "cost_usd": f64, "outcome": "played" | "wav_fallback" }`。
  - 以 `0600` 追加写，写入失败 best-effort 告警 stderr 且不阻断已发送文本回复；读取侧按 §1.5 遥测特例跳过坏行并计数告警。
- **`web.token`**（`Paths::serve_web_token()`，§1.5 纯文本密钥显式例外，不加 `schema_version`）：
  - 权限 `0600` 原子创建；仅当文件缺失（`NotFound`）时使用 24 字节 OS CSPRNG 生成 48 位小写十六进制令牌并原子落盘。
  - 文件已存在但不可读，或去除首尾空白后长度 `< 16` 字符时明确报错，绝不静默覆盖重生成。
- **`voice/*.wav`**（`Paths::serve_voice_dir()`）：
  - 临时合成音频目录与文件权限为 `0700`/`0600`；播放成功后删除临时 WAV，无播放器或播放失败时保留在磁盘并记录路径作为降级交付。
