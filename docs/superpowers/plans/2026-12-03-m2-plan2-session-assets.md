# M2.1 上半：资产库、单写者会话与 Markdown 导出执行计划（M2 Plan 2）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

冻结实现 `1abbd12` 已通过 Linux、macOS、Windows 原生 Push CI。复评修复与验收结果见 [Plan 2 归档](../../archive/m2-plan2-session-assets/README.md)。

**Goal:** 在 `arbitrate-state` 与 `arbitrate-surfaces` 交付 M2.1 批 A 上半（`atomic` 共享原子写与纯 `std` 时间/CSPRNG 原语、`assets` 内容寻址图片/文档资产库、`session` Rust 自有 v1 单写者 JSONL 会话存储与四入口读取恢复矩阵、`sessionexport` 确定性 Markdown 渲染），满足 `docs/m2-state-schema.md` §1/§2/§7/§9、`docs/m2-test-matrix.md` `#1`/`#2`（state 层）/`#6`（session 域）/`#7` 以及三平台原生 CI 门禁。

**Architecture:** 基于 `main` 的评审基线 `71b15cbe9a9af53a3ea159501a485369d1730b78` 创建 `feat/m2-plan2-session-assets`，与并行的 Plan 3 保持模块边界。Task 1 提供原子写、目录权限、UTC 时间与 OS CSPRNG，Task 2 提供类型检查和限读的资产库，Task 3 提供会话 DTO、规范 ID、修复与分叉，Task 4 提供托管会话单写者、独立 transcript 保存及四入口恢复，Task 5 提供确定性 Markdown 导出，Task 6 完成验证和归档。

**Tech Stack:** Rust `1.90.0`（`rust-toolchain.toml` 固定）· edition `2024` · `std::fs::File::try_lock` · `serde` / `serde_json`（禁开 `preserve_order`）· `sha2` · `base64` · Unix 资产非阻塞打开复用已锁定的 `libc` · 纯 `std` UTC 历法换算与 OS CSPRNG（Unix `/dev/urandom`、Windows `BCryptGenRandom`，熵源失败显式报错）。

## Global Constraints

- **工具链与锁定构建**：固定 Rust `1.90.0`（edition `2024`），全部构建、Clippy、测试和依赖审计使用 `--locked`；九个自有 workspace package 统一继承 `version = "0.1.0"` 与 `license = "MIT"`；每个代码任务提交前均须通过 `cargo fmt --check --all`、`cargo clippy` 与受影响测试。
- **单静态二进制与锁文件（D05）**：沿用锁文件中已有的第三方包及版本。Task 2 只增加 `arbitrate-state` 到 Unix 目标的既有 `libc`（`0.2.191`）依赖边，Task 5 只增加 `arbitrate-surfaces` 到 `arbitrate-core`、`arbitrate-state` 和 `serde_json` 的依赖边。持久化时间使用 Unix epoch 秒（`i64`，UTC），不引入 `chrono` 或 `time`。
- **严格分层与外部依赖禁令（D02）**：`arbitrate-state` 的 workspace 内部依赖仅为 `arbitrate-core`，外部传递闭包禁含 `reqwest`、`hyper`、`hyper-util`、`h2`、`rustls`、`tokio-rustls`、`native-tls`、`ratatui`、`crossterm`、`tokio`、`landlock`。`arbitrate-surfaces::sessionexport` 仅新增 `arbitrate-core`、`arbitrate-state` 与 `serde_json` 依赖。
- **前缀缓存键序不变量（D03）**：workspace 禁开 `serde_json/preserve_order`，保证 `serde_json::Value` 基于 `BTreeMap` 的确定性键序。
- **Rust 原生持久化与品牌边界（D01 / D18）**：数据根 `~/.arbitrate`（`$SEEK_HOME` 覆盖）、项目目录 `<canonical_cwd>/.arbitrate`，无 `~/.seek`/`.seek` 回退，不兼容旧 Go 数据；环境变量沿用 `SEEK_HOME` / `SEEK_SESSIONS_DIR`；导出 Markdown 标题适配为 `# arbitrate session <id>`；保持冻结资产 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 原字节不变；不编译、不运行上游 Go 代码。
- **单写者锁统一约束（D08）**：`SessionWriter` 不可变绑定 `id` 与绝对数据路径，使用稳定的同级 `<id>.lock`。`save_to` / `save_to_at` 专用于独立 transcript，使用同级 `<filename>.lock`，拒绝托管 `<id>.jsonl`、保留的 `.lock` 文件名及其平台别名。写入失败不得提前发布内存提交状态。部分追加失败后，先恢复合法 JSONL 边界再继续追加。
- **并行 Plan 2 ∥ Plan 3 边界协同**：Plan 2 负责 `arbitrate-state` 的 `atomic.rs`、`assets.rs`、`session/*` 及对应测试，并负责 `arbitrate-surfaces::sessionexport`。`crates/arbitrate-state/src/lib.rs` 仅增量导出 `atomic`、`assets`、`session`。共享的 manifest 和 `Cargo.lock` 合并时保留双方依赖边，并重新执行依赖图和锁定门禁。
- **GitHub 集成流程**：从同步后的 `main`（`71b15cb`）创建功能分支 `feat/m2-plan2-session-assets`；每项任务完成后独立提交（Conventional Commits）；冻结实现 SHA 的 Linux/macOS/Windows 三平台原生 CI 全绿后，在功能分支更新 `docs/MIGRATION.md` §3 Plan 2 行状态并编写 `docs/archive/m2-plan2-session-assets/README.md`（仅相对链接本计划原件与 §行为覆盖记录，不复制计划全文快照），提交后发 PR 目标 `main`，使用 merge commit 合并。

---

## 文件改动总览

| 任务 | 新建 / 修改路径 | 职责边界 |
|---|---|---|
| Task 1 | Create: `crates/arbitrate-state/src/atomic.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs` | 共享原子写原语（排他 `.tmp` + `sync_all` + `rename` + Windows 共享冲突重试 + 失败清理 `.tmp`）、仅对新建目录逐级设 `0700`（不改写已有目录权限）、文件 `0600`、纯 `std` UTC RFC 3339 / 紧凑时间戳、失败即报错的跨平台 8 字节 OS CSPRNG |
| Task 2 | Create: `crates/arbitrate-state/src/assets.rs`, `crates/arbitrate-state/tests/assets.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs`, `crates/arbitrate-state/Cargo.toml`, `Cargo.lock` | 项目级内容寻址资产库（`sha256[:6]+ext`、资产名守卫、拒绝非普通文件、Unix 非阻塞打开、按句柄限读 `max + 1`、32 MiB/100 MiB 上限、去重与原子写失败恢复） |
| Task 3 | Create: `crates/arbitrate-state/src/session/mod.rs`, `crates/arbitrate-state/src/session/model.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs` | Session v1 领域类型与磁盘 DTO（Line 1 18 字段 `SessionHeader`、Lines 2..N `DiskMessage`/`DiskToolCall`/`DiskImageRef`/`DiskFileRef` 校验与转换）、严格 32 字符 `YYYYMMDD-HHMMSS-<16 lowercase hex>` ID 校验与熵源错误传播、`Session::repair` / `Session::fork` |
| Task 4 | Create: `crates/arbitrate-state/src/session/store.rs`, `crates/arbitrate-state/tests/session.rs`, `crates/arbitrate-state/tests/session_nosave.rs`, `crates/arbitrate-state/tests/corruption.rs`<br>Modify: `crates/arbitrate-state/src/session/mod.rs` | 托管会话单写者与独立 transcript 锁边界、首行原子发布、持锁续作与原始已提交记录保留、失败后重写再追加、§2.6 四入口矩阵、列表、两进程锁验收及 state 层无盘验证 |
| Task 5 | Modify: `crates/arbitrate-surfaces/Cargo.toml`, `Cargo.lock`, `crates/arbitrate-surfaces/src/lib.rs`<br>Create: `crates/arbitrate-surfaces/src/sessionexport.rs`, `crates/arbitrate-surfaces/tests/sessionexport.rs` | 为 `arbitrate-surfaces` 接入 `arbitrate-core`/`arbitrate-state`/`serde_json` 并更新 `Cargo.lock` 本地边；交付纯函数 `sessionexport::render`（含 `data:` URL 防泄漏占位符与确定性紧凑 JSON 结构化参数格式）及精确 fixture / 折叠 / Unicode / 内嵌围栏测试 |
| Task 6 | Modify: `docs/MIGRATION.md`、`docs/m2-state-schema.md`、`docs/DECISIONS.md`、`docs/plans/m2-headless-agent.md`<br>Create: `docs/archive/m2-plan2-session-assets/README.md`<br>Commit plan: `docs/superpowers/plans/2026-12-03-m2-plan2-session-assets.md` | 本地全量门禁、行为覆盖记录终审、推送并等待三平台原生 CI 通过、在同一 PR 同步状态、归档及受影响的权威契约 |

---

## 行为覆盖记录（上游测试与设计锚点 → Rust 用例 / 偏差）

> 本表作为 Plan 2 签收时的单一可复用行为覆盖记录，供 `docs/archive/m2-plan2-session-assets/README.md` 与 M2.5 里程碑收口直接引用核对。参照上游锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`。

### A. `internal/assets` → `arbitrate-state::assets`

| 上游测试 / 设计锚点 | 目标 Rust 验收用例 | 覆盖状态 / 偏差与负责阶段 |
|---|---|---|
| `assets_test.go::TestStore_ContentAddressedAndDedup` | `crates/arbitrate-state/tests/assets.rs::store_image_content_addressed_and_dedup` | 完整覆盖（12 hex + 小写 ext、去重、零 `.tmp` 残留） |
| `assets_test.go::TestStore_UnsupportedExt` | `crates/arbitrate-state/tests/assets.rs::store_image_rejects_unsupported_and_doc_extensions` | 完整覆盖（含文档扩展名反向拒绝） |
| `assets_test.go::TestStore_SizeGate` | `crates/arbitrate-state/tests/assets.rs::store_image_enforces_size_cap_without_global_mutation` | 完整覆盖（通过 `*_with_max` 参数注入替代 Go 全局可变变量，支持并行测试） |
| `assets_test.go::TestLoad_DataURL` | `crates/arbitrate-state/tests/assets.rs::load_image_returns_base64_data_url` | 完整覆盖（含 `.png`/`.jpg`/`.jpeg`/`.webp`/`.gif` MIME 映射与未知后缀回退 `application/octet-stream`） |
| `assets_test.go::TestLoad_Missing` | `crates/arbitrate-state/tests/assets.rs::load_image_and_doc_missing_return_not_found_error` | 完整覆盖（明确返回 `AssetsError::NotFound`，区隔于发送层 never-error 降级） |
| `assets_test.go::TestPath_TraversalGuard` | `crates/arbitrate-state/tests/assets.rs::resolve_path_rejects_cross_os_traversal_and_accepts_flat_names` | 完整覆盖（拒空串、`.`、`..`、`../x.png`、`a\b.png`、`sub/x.png`、NUL、盘符前缀 `C:x.png`） |
| `assets_test.go::TestStoreFile` | `crates/arbitrate-state/tests/assets.rs::store_file_reads_and_stores` | 完整覆盖（含普通文件校验与有界读取） |
| `assets_test.go::TestStoreDoc` | `crates/arbitrate-state/tests/assets.rs::store_doc_content_addressed_dedup_ext_and_cap` | 完整覆盖（`.pdf/.doc/.docx/.ppt/.pptx` 白名单、大小写归一化、图片后缀拒绝、100 MiB 默认上限及可注入上限） |
| `assets_test.go::TestLoadDoc` | `crates/arbitrate-state/tests/assets.rs::load_doc_bytes_guards_traversal_missing_and_cap` | 完整覆盖 |
| `m2-test-matrix.md #7` / `m2-state-schema.md §1.3`（有界读取、拒非普通文件、原子写失败恢复、目录/文件权限、Windows 重试） | `crates/arbitrate-state/tests/assets.rs::bounded_read_stops_at_max_plus_one_and_rejects_non_regular_file`<br>`crates/arbitrate-state/src/assets.rs::tests::{atomic_write_failure_preserves_dir_and_cleans_tmp,bounded_reader_enforces_small_and_default_caps,asset_open_uses_nonblocking_flag}`<br>`crates/arbitrate-state/src/atomic.rs::tests::*` | 打开前及按句柄校验文件类型，Unix 以 `O_NONBLOCK` 防止被换成 FIFO 时挂起。计数 reader 验证可注入上限和默认 32 MiB/100 MiB 上限均至多读 `max + 1` 字节。新建目录逐级 `0700` 并保留已有目录权限。测试覆盖真实 `rename` 失败清理 `.tmp` 及注入 Windows 共享冲突重试。 |
| `m2-headless-agent.md §M2.1` / `m2-test-matrix.md #7`（项目资产名边界） | `crates/arbitrate-state/tests/assets.rs::managed_asset_load_and_dedup_reject_links`<br>`crates/arbitrate-state/src/assets.rs::tests::managed_open_rejects_link_replaced_after_precheck` | 对托管条目检查路径与打开的文件句柄，加载和去重均拒绝跟随符号链接或 Windows 重解析点。显式传入的源文件路径仍可解析到普通文件。 |

### B. `internal/session` → `arbitrate-state::session`

| 上游测试 / 设计锚点 | 目标 Rust 验收用例 | 覆盖状态 / 偏差与负责阶段 |
|---|---|---|
| `session_test.go::TestSaveLoad_Roundtrip` | `crates/arbitrate-state/tests/session.rs::create_append_commit_and_load_roundtrip` | 完整覆盖（含 `cumulative_cost_usd` 锁定成本与 `Usage` 往返，对齐 `D04`） |
| `session_test.go::TestSaveTo_ArbitraryPathRoundtrip` & `TestSaveTo_RejectsEmpty` & `TestLoadFrom_ArbitraryPathRoundtrip` | `crates/arbitrate-state/tests/session.rs::{save_to_and_load_from_arbitrary_path_roundtrip_and_validation,save_to_rejects_managed_transcript_and_lock_destinations}` | 保留独立 `nested/transcript.jsonl`，文件名可与首行 ID 不同。独立写入持同级 `<filename>.lock`。托管数据和锁文件命名空间及其别名均拒写，持锁和释放后都验证原字节。 |
| `session_test.go::TestSaveLoad_PreservesEffort` & `TestSaveLoad_PreservesGoal` | `crates/arbitrate-state/tests/session.rs::header_omits_empty_optional_fields_and_preserves_non_empty` | 完整覆盖（空 `effort`/`goal`/`plan=false`/`parent_id`/`system_prompt`/`tools` 省略键，非空精确往返） |
| `session_test.go::TestSave_AtomicViaTempThenRename` | `crates/arbitrate-state/tests/session.rs::save_atomic_leaves_no_tmp_and_sets_0600_mode` | 完整覆盖（同目录排他 `.tmp` + `sync_all` + `rename`，零 `.tmp` 残留，Unix `0600`/`0700`） |
| `session_test.go::TestSave_RejectsEmptyID` & `TestLoad_RejectsTraversal` | `crates/arbitrate-state/tests/session.rs::store_rejects_empty_traversal_and_non_canonical_ids` | 完整覆盖（**严格收紧至 `m2-state-schema.md §2.1` 规范格式**：仅接受精确 32 字符 `YYYYMMDD-HHMMSS-<16 lowercase hex>`，拒绝空串、`.`、`..`、`../x`、`a/b`、`a\b`、`x.y`、大写 hex、短后缀及 `CON`/`NUL`/`COM1`/`LPT1` 等 Windows 保留设备名） |
| `session_test.go::TestLatest_EmptyStoreReturnsNil` & `TestLatest_PicksMostRecentlyUpdated`、`m2-test-matrix.md #2` | `crates/arbitrate-state/tests/session.rs::latest_empty_and_picks_most_recently_updated`<br>`crates/arbitrate-state/tests/session_nosave.rs::latest_with_torn_tail_keeps_selected_id_across_read_modes` | 按合法首行的 `updated_at` 选定 ID，空目录或目录不存在均返回 `Ok(None)`。较新会话含未提交残尾时仍选中原 ID，再按入口严格报错、告警只读或持锁截断。 |
| `session_test.go::TestList_SortedByRecency` & `TestList_CollectsLoadErrors` | `crates/arbitrate-state/tests/session.rs::list_sorted_newest_first_and_collects_corrupt_errors` | 完整覆盖（首行元数据按 `updated_at` 降序，无效首行与未知版本收归 `errors`，消息完整性由相应读取入口校验） |
| `session_test.go::TestGenerateID_IsSortable` & `TestGenerateID_FormatAndUniqueness` | `crates/arbitrate-state/src/session/model.rs::tests::generate_id_format_sortable_unique_and_propagates_entropy_error` | 完整覆盖（精确 32 字符 `YYYYMMDD-HHMMSS-<16 lowercase hex>`，500 次同秒无碰撞；**有意收紧**：系统 CSPRNG 失败时返回 `SessionError::Entropy`，不做弱哈希静默兜底） |
| `session_test.go::TestFork_NewIDParentLinkAndIndependentMessages` & `TestFork_DeepCopiesToolCalls` & `TestFork_SaveRoundtripPreservesParent` | `crates/arbitrate-state/tests/session.rs::fork_creates_independent_child_and_roundtrips_parent_id`<br>`crates/arbitrate-state/tests/session.rs::fork_requires_initial_commit_before_append` | 完整覆盖（独立深拷贝 `messages`/`tool_calls`/`images`/`files`，重置 `turns`/`tool_calls`/`usage`/`cumulative_cost_usd`）。首次保存前禁止追加，保存后按继承历史、子会话新消息的顺序分页。 |
| `session_test.go::TestRepair_*` 与 `session.go::repairMessages` | `crates/arbitrate-state/src/session/model.rs::tests::repair_*` | 覆盖 6 个基础场景，并验证最近一组工具调用完整时保留后续有效历史，即使更早有孤儿调用。 |
| `session_test.go::TestSaveLoad_Roundtrip_Images` & `TestSaveLoad_Roundtrip_Files` | `crates/arbitrate-state/tests/session.rs::roundtrip_images_strips_url_and_preserves_files_and_strips_tool_index` | 完整覆盖（`ImagePart::url` 与 `ToolCall::index` 剥离不落盘，`DiskFileRef` 四元组精确往返） |
| `readpath_test.go::TestNewStoreAt` & `TestLoadHeader` & `TestLoadHeaderErrors` | `crates/arbitrate-state/tests/session.rs::store_at_and_load_header_semantics` | 完整覆盖（有意增强：`Store::at` 懒建目录以支持 `--no-save` 零写盘；显式 `ensure_dir` 可预建 `0700` 目录） |
| `readpath_test.go::TestReadMessagesPage*` 与 `m2-state-schema.md §2.3/§2.6` | `crates/arbitrate-state/tests/session.rs::read_messages_page_*` & `crates/arbitrate-state/tests/corruption.rs::read_messages_page_*` | 覆盖分页、`has_more`、`predicted_next` 原样透传、空会话、有效 JSON 缺 LF 和 EOF 未提交残尾。按 Rust Schema 将换行结尾的空白记录视为完整坏行（有意区别于上游空行容忍），且分页窗口外的已提交坏行仍报错。 |
| `listproject_test.go::TestListProject` & `TestListProject_NoneInProject` | `crates/arbitrate-state/tests/session.rs::list_project_oldest_first_and_skips_forks` | 完整覆盖（按 `core::paths::project_id(cwd)` 分桶、跳过 `parent_id != ""`、按 `updated_at` 升序） |
| `m2-state-schema.md §2.5` & `D08` & `m2-test-matrix.md #1`（单写者生命周期与原子提交） | Task 4 的并发、缺 LF、写入失败、追加恢复及 `AgentEnd` 预测二次提交测试 | 验证发布前争用、稳定锁保留、目标身份固定、跨原子替换不复用旧句柄。失败后保留上一代磁盘与内存提交状态，拒绝在不确定的尾段后继续追加，成功重写后允许重试。 |
| `m2-state-schema.md §2.6` & `D09` & `m2-test-matrix.md #6`（4×5 读取/恢复损坏矩阵） | `crates/arbitrate-state/tests/corruption.rs::*` | 完整覆盖（Session 域全 4 入口 × 5 类异常；Memory/Soul/SkillStats/Trust 域损坏测试由 Plan 3 与 Plan 6 按 `m2-test-matrix.md #6` 补齐） |
| `m2-state-schema.md §9.1` & `D10` & `m2-test-matrix.md #2`（`--no-save` state 层零写盘基线） | `crates/arbitrate-state/tests/session_nosave.rs::nosave_uncreated_dirs_stay_none`<br>`crates/arbitrate-state/tests/session_nosave.rs::nosave_readonly_resume_with_torn_tail_makes_zero_disk_writes` | 覆盖 `#2` state 层单元验收（目录树 + 字节前后全等对照）；完整 CLI 三目录 + hooks/MCP/OpenCode 分支端到端验收归 **M2.4/M2.5 Plan 7**（`tests/cli_session_nosave.rs`） |

### C. `internal/sessionexport` → `arbitrate-surfaces::sessionexport`

| 上游测试 / 设计锚点 | 目标 Rust 验收用例 | 覆盖状态 / 偏差与负责阶段 |
|---|---|---|
| `export_test.go::TestRender_MultiTurnRoleSections` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_multi_turn_role_sections_and_metadata` | 完整覆盖（**有意品牌适配 `D18`**：标题 `# arbitrate session <id>` 替代 `# seek session <id>`；补测 `Branched from`、`cache hit`、`System` 与自定义角色） |
| `export_test.go::TestRender_ToolCallsFoldedToSummaryLines` | `crates/arbitrate-surfaces/tests/sessionexport.rs::{render_tool_calls_and_results_folded,render_structured_tool_args_exact_fixture,render_tool_args_line_breaks_exact_fixture}` | **有意偏差**：结构化 JSON 参数 `array`/`object`/`null` 采用紧凑确定性 JSON 文本如 `["a","b"]`、`{"a":1}`、`null`。字符串值无外引号，回退取 trim 后的原文。在解码键、字符串值和回退原文中将实际 CR/LF 转义为可见的 `\r`/`\n`，避免上游边界输入产生跨行摘要。 |
| `export_test.go::TestRender_ArgumentFoldingBounds` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_argument_folding_bounds` | 完整覆盖（最多 3 键 + `…(+1 more)`，转义后单值最多 60 字符、参数摘要最多 160 字符）。 |
| `export_test.go::TestRender_ImagePlaceholders` + `m2-headless-agent.md §M2.1` 文档占位符与禁内联字节 | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_image_and_file_placeholders_without_inlining` | 完整覆盖（**有意安全收紧**：当 `ImagePart.asset` 为空而 `ImagePart.url` 以 `data:` 开头（ASCII 大小写不敏感）时，绝不截断输出 base64 载荷，有逗号分隔且 MIME 合法时渲染为 `*[image: (inline data: <mime>)]*`，缺逗号、缺 MIME 或 MIME 非法时渲染为 `*[image: (inline data)]*`；普通远程 URL 与本地资产按 120 字符截断；文档渲染为 `*[file: <ref>]*`） |
| `export_test.go::TestRender_EmptySession` & `TestRender_NilSession` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_empty_and_none_session` | 完整覆盖（`render(&empty)` 仅输出元数据头；`render_opt(None)` 返回 `""`；空 User/Assistant 渲染 `*(empty)*`） |
| `export_test.go::TestRender_Deterministic` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_is_deterministic_and_omits_predicted_next` | 完整覆盖（重复渲染字节全等，且 `predicted_next` 永不出现在导出文本） |
| `export_test.go::TestRender_TruncateRuneSafe` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_truncation_is_unicode_char_safe` | 完整覆盖（CJK 与多字节 emoji 在参数值、整行参数、工具结果与图片/文档引用截断下均不切碎 UTF-8、不含 `U+FFFD`） |
| `export_test.go::TestRender_ToolNameUnresolvable` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_unresolvable_tool_name_falls_back_to_tool` | 完整覆盖（`m.name` → `tool_call_id` 索引 → `"tool"`） |
| `export_test.go::TestRender_FenceEscapesInnerFence` | `crates/arbitrate-surfaces/tests/sessionexport.rs::render_thinking_fence_escapes_nested_backticks` | 完整覆盖（内含 ```` ``` ```` 时外围自适应扩为 ````` ```` `````，内含 4 反引号时扩为 5 反引号） |

---

### Task 1: `arbitrate-state::atomic` 共享原子写、目录权限与纯 `std` 时间/CSPRNG 原语

**Files:**
- Create: `crates/arbitrate-state/src/atomic.rs`
- Modify: `crates/arbitrate-state/src/lib.rs`

**Interfaces:**
- Consumes: Rust `std`
- Produces:
  - `pub fn ensure_dir_0700(dir: &Path) -> io::Result<()>`（仅对本次新建的每一级目录设置 `0700`，绝不改动已存在祖先或目标目录的原有权限）
  - `pub fn set_file_mode_0600(path: &Path) -> io::Result<()>`
  - `pub fn write_atomic(path: &Path, data: &[u8], file_mode: u32) -> io::Result<()>`
  - `pub fn write_atomic_0600(path: &Path, data: &[u8]) -> io::Result<()>`
  - `pub(crate) fn write_atomic_with_rename<F>(path: &Path, data: &[u8], file_mode: u32, rename_fn: F) -> io::Result<()> where F: FnMut(&Path, &Path) -> io::Result<()>`
  - `pub fn unix_now_secs() -> i64`
  - `pub fn civil_from_unix_secs(secs: i64) -> (i64, u32, u32, u32, u32, u32)`
  - `pub fn format_rfc3339_utc(secs: i64) -> String`
  - `pub fn format_compact_utc(secs: i64) -> io::Result<String>`（仅接受 `0000..=9999` 年，确保恒输出 15 字符 `YYYYMMDD-HHMMSS`）
  - `pub fn random_bytes_8() -> io::Result<[u8; 8]>`（OS CSPRNG；熵源失败显式返回 `io::Error`，无弱哈希兜底）

- [ ] **Step 1: 从已同步的 `main` 创建功能分支**

```sh
git switch main
git pull --ff-only origin main
git switch -c feat/m2-plan2-session-assets
git status --short --branch
```

Expected: 位于分支 `feat/m2-plan2-session-assets`，基线为 `71b15cb`。

- [ ] **Step 2: 创建 `crates/arbitrate-state/src/atomic.rs` 骨架与单元测试（RED）**

在 `crates/arbitrate-state/src/lib.rs` 导出 `pub mod atomic;`，在 `crates/arbitrate-state/src/atomic.rs` 先用 `todo!()` 实现体并编写以下 9 项单元测试：
1. `write_atomic_0600_creates_and_replaces_without_tmp_leftovers`（写入、覆盖、验证无 `.tmp` 残留，Unix 校验新建文件 `0o600` 与新建目录 `0o700`）
2. `write_atomic_retries_sharing_violation_then_succeeds`（经 `write_atomic_with_rename` 注入 2 次 `io::ErrorKind::PermissionDenied` 或 `raw_os_error == 32` 后成功，验证最终内容正确且无 `.tmp`）
3. `write_atomic_cleans_tmp_and_preserves_existing_on_permanent_failure`（已有目标文件内容 `"old"`，注入持续失败的 `rename_fn`，断言返回错误、原文件仍为 `"old"`、目录内零 `.tmp` 文件）
4. `ensure_dir_0700_sets_mode_on_all_new_dirs_without_modifying_existing`（Unix：预创建 `root/existing` 并显式设 `0o755`，再调用 `ensure_dir_0700(root/existing/mid/leaf)`，断言 `existing` 保持 `0o755` 未被改动，而 `mid` 与 `leaf` 均为 `0o700`）
5. `civil_and_rfc3339_handle_epoch_leap_year_and_pre_epoch`（校验 `0` → `1970-01-01T00:00:00Z`、`2026-01-21T10:30:45Z`、`2024-02-29T23:59:59Z`、负时间戳 `-1` → `1969-12-31T23:59:59Z`。`i64::MIN` 和 `i64::MAX` 在 Markdown 显示为明确标注的 Unix 秒）
6. `format_compact_utc_matches_session_id_prefix_and_rejects_out_of_range`（校验 `2026-01-21T10:30:45Z` → `Ok("20260121-103045")`，以及年份 `< 0` 或 `> 9999` 返回 `Err`）
7. `random_bytes_8_produces_distinct_os_csprng_values`（连续调用 128 次均返回 `Ok`、全部唯一且非全零）
8. `ensure_dir_0700_is_idempotent_on_existing_dir`（对已存在目录重复调用返回 `Ok(())` 且不报错）
9. `ensure_dir_0700_rejects_existing_non_directory`（普通文件作为目标和祖先两种情况均返回错误，原文件字节不变）

- [ ] **Step 3: 运行测试确认失败（RED）**

Run: `cargo test -p arbitrate-state --locked --lib atomic::tests`
Expected: FAIL（`not yet implemented`）。

- [ ] **Step 4: 实现 `crates/arbitrate-state/src/atomic.rs` 完整逻辑**

关键实现代码：
- **逐级新建目录 `0700`（不改写已有目录权限）**：
  ```rust
  #[cfg(unix)]
  fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
      use std::os::unix::fs::PermissionsExt;

      std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
  }

  #[cfg(not(unix))]
  fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
      Ok(())
  }

  pub fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
      if dir.as_os_str().is_empty() {
          return Ok(());
      }
      let mut missing = Vec::new();
      let mut cur = dir;
      loop {
          match std::fs::metadata(cur) {
              Ok(meta) if meta.is_dir() => break,
              Ok(_) => {
                  return Err(io::Error::new(
                      io::ErrorKind::NotADirectory,
                      format!("not a directory: {}", cur.display()),
                  ));
              }
              Err(err) if err.kind() == io::ErrorKind::NotFound => {}
              Err(err) => return Err(err),
          }
          missing.push(cur.to_path_buf());
          match cur.parent() {
              Some(parent) if !parent.as_os_str().is_empty() && parent != cur => cur = parent,
              _ => break,
          }
      }
      for sub in missing.into_iter().rev() {
          #[cfg(unix)]
          let builder = {
              use std::os::unix::fs::DirBuilderExt;

              let mut builder = std::fs::DirBuilder::new();
              builder.mode(0o700);
              builder
          };
          #[cfg(not(unix))]
          let builder = std::fs::DirBuilder::new();
          match builder.create(&sub) {
              Ok(()) => {
                  // 仅对本次新建的目录显式校准 0o700（抵消极端 umask），不触碰既有目录。
                  set_mode(&sub, 0o700)?;
              }
              Err(e) if e.kind() == io::ErrorKind::AlreadyExists && sub.is_dir() => {}
              Err(e) => return Err(e),
          }
      }
      Ok(())
  }
  ```
- **排他临时文件命名与原子替换**：
  - 使用 `static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);` 构造同目录 `<filename>.<pid>.<counter>.tmp`。
  - 先对父目录调用 `ensure_dir_0700(parent)`。
  - `OpenOptions::new().write(true).create_new(true)`（Unix 设 `.mode(file_mode)`）；遇 `ErrorKind::AlreadyExists` 递增重试。
  - `file.write_all(data)` → `file.sync_all()` → `drop(file)` → `set_mode(&tmp, file_mode)`。任一步骤出错立即 `let _ = std::fs::remove_file(&tmp);` 并返回错误。
  - `rename` 遇 `err.kind() == io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(32)` 时有界重试最多 8 次（退避 `5ms * attempt`），最终失败或不可重试错误均清理 `&tmp` 并返回错误。
- **Howard Hinnant 纯 `std` UTC 历法换算**：使用 `div_euclid(86_400)` / `rem_euclid(86_400)` 与 `era = z.div_euclid(146_097)`，安全覆盖公元前后及闰年。`format_compact_utc` 仅接受 `year in 0..=9999`，超界返回 `io::Error::new(ErrorKind::InvalidInput, ...)`。`format_rfc3339_utc` 在相同年份范围输出 RFC 3339，超出时输出 `Unix seconds: <secs>`，使导出仍可展示该 `i64` 且不误标为 RFC 3339。
- **OS CSPRNG 8 字节（无弱哈希兜底）**：
  - `#[cfg(unix)]`：打开 `/dev/urandom` 并 `read_exact(&mut buf)`，失败直接返回 `io::Error`。
  - `#[cfg(windows)]`：`#[link(name = "bcrypt")] unsafe extern "system" { fn BCryptGenRandom(h_alg: *mut core::ffi::c_void, pb_buffer: *mut u8, cb_buffer: u32, dw_flags: u32) -> i32; }`，调用 `BCRYPT_USE_SYSTEM_PREFERRED_RNG = 0x0000_0002`，状态码非 `0` 直接返回 `io::Error::other(format!("BCryptGenRandom failed: NTSTATUS 0x{status:08x}"))`。

- [ ] **Step 5: 运行格式、Clippy 与测试验证（GREEN）**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings
cargo test -p arbitrate-state --locked --lib atomic::tests -- -q
```

Expected: 适用于当前平台的测试全部通过（Unix 9 项，Windows 8 项），零格式与 Clippy 警告。

- [ ] **Step 6: 提交 Task 1**

```sh
git add crates/arbitrate-state/src/atomic.rs crates/arbitrate-state/src/lib.rs
git commit -m "feat(state): 新增共享原子写原语与纯 std 时间随机工具"
```

---

### Task 2: `arbitrate-state::assets` 内容寻址图片与文档资产库

**Files:**
- Create: `crates/arbitrate-state/src/assets.rs`
- Create: `crates/arbitrate-state/tests/assets.rs`
- Modify: `crates/arbitrate-state/src/lib.rs`、`crates/arbitrate-state/Cargo.toml`、`Cargo.lock`

**Interfaces:**
- Consumes: `crate::atomic::{ensure_dir_0700, write_atomic_0600}`、`sha2::Sha256`、`base64::engine::general_purpose::STANDARD`、Unix 上的 `libc::{O_NONBLOCK, O_NOFOLLOW}`、Windows 上的 `std::os::windows::fs::{MetadataExt, OpenOptionsExt}`
- Produces:
  - `pub const DEFAULT_MAX_IMAGE_BYTES: usize = 32 << 20;`
  - `pub const DEFAULT_MAX_DOC_BYTES: usize = 100 << 20;`
  - `pub enum AssetsError { UnsupportedImageExt(String), UnsupportedDocExt(String), Oversize { kind: &'static str, size: usize, max: usize }, InvalidName(String), NotRegularFile { path: PathBuf }, NotFound { name: String, path: PathBuf }, Io { path: PathBuf, source: io::Error } }`
  - `pub fn resolve_path(dir: &Path, asset: &str) -> Result<PathBuf, AssetsError>`
  - `pub fn store_image(dir: &Path, orig_name: &str, data: &[u8]) -> Result<String, AssetsError>`
  - `pub fn store_image_with_max(dir: &Path, orig_name: &str, data: &[u8], max_bytes: usize) -> Result<String, AssetsError>`
  - `pub fn store_file(dir: &Path, src: &Path) -> Result<String, AssetsError>`
  - `pub fn store_file_with_max(dir: &Path, src: &Path, max_bytes: usize) -> Result<String, AssetsError>`
  - `pub fn store_doc(dir: &Path, orig_name: &str, data: &[u8]) -> Result<String, AssetsError>`
  - `pub fn store_doc_with_max(dir: &Path, orig_name: &str, data: &[u8], max_bytes: usize) -> Result<String, AssetsError>`
  - `pub fn store_doc_file(dir: &Path, src: &Path) -> Result<String, AssetsError>`
  - `pub fn store_doc_file_with_max(dir: &Path, src: &Path, max_bytes: usize) -> Result<String, AssetsError>`
  - `pub fn load_image_data_url(dir: &Path, asset: &str) -> Result<String, AssetsError>`
  - `pub fn load_image_data_url_with_max(dir: &Path, asset: &str, max_bytes: usize) -> Result<String, AssetsError>`
  - `pub fn load_doc_bytes(dir: &Path, asset: &str) -> Result<Vec<u8>, AssetsError>`
  - `pub fn load_doc_bytes_with_max(dir: &Path, asset: &str, max_bytes: usize) -> Result<Vec<u8>, AssetsError>`

- [ ] **Step 1: 编写 `crates/arbitrate-state/src/assets.rs` 骨架（含内部有界读取单测）与 `crates/arbitrate-state/tests/assets.rs`（RED）**

在 `crates/arbitrate-state/Cargo.toml` 声明 Unix 专用依赖，复用 `Cargo.lock` 已有的 `libc 0.2.191`：

```toml
[target.'cfg(unix)'.dependencies]
libc = "0.2.191"
```

运行 `cargo metadata --format-version 1 > /dev/null` 刷新锁文件，核对 `git diff -- Cargo.lock` 仅在 `arbitrate-state` 的依赖列表加入 `"libc"`，并运行 `cargo test --locked --test dependency_graph -- -q`。在 `crates/arbitrate-state/src/lib.rs` 导出 `pub mod assets;`。
1. 在 `assets.rs` 内嵌 `#[cfg(test)] mod tests` 编写 `bounded_reader_enforces_small_and_default_caps`：使用包裹 `std::io::repeat(b'A')` 的 `CountingReader` 分别验证：
   - 可注入上限 `max_bytes = 64`：`read_bounded_from_reader` 返回 `AssetsError::Oversize`，且底层 `CountingReader` 实际读取字节数 **严格等于 `65`（`max + 1`）**；
   - 默认图片上限 `DEFAULT_MAX_IMAGE_BYTES`（32 MiB）：`read_bounded_from_reader` 返回 `AssetsError::Oversize`，且实际读取字节数 **严格等于 `DEFAULT_MAX_IMAGE_BYTES + 1`**；
   - 默认文档上限 `DEFAULT_MAX_DOC_BYTES`（100 MiB）：`read_bounded_from_reader` 返回 `AssetsError::Oversize`，且实际读取字节数 **严格等于 `DEFAULT_MAX_DOC_BYTES + 1`**。
   另加 Unix 单测 `asset_open_uses_nonblocking_flag` 用临时普通文件走实际打开辅助函数，再用 `libc::fcntl(fd, libc::F_GETFL)` 断言成功且 `O_NONBLOCK` 已设置，覆盖路径在预检后被换成 FIFO 时的非阻塞打开约束。
   - `managed_open_rejects_link_replaced_after_precheck` 在托管条目的预检之后、调用实际打开函数之前，通过私有测试注入点把普通文件换成指向临时目录中外部普通文件的链接。对加载、去重共用的打开流程断言返回错误，且外部文件和链接均保持原样。
   - `atomic_write_failure_preserves_dir_and_cleans_tmp` 先存合法资产 `existing`。通过私有发布回调，在目标检查通过后、实际 `write_atomic_0600` 调用前于目标路径创建非空目录，触发真实 `rename` 失败。断言返回 `AssetsError::Io`、两个既有条目的内容保留、目录内零 `.tmp` 残留。
2. 在 `crates/arbitrate-state/tests/assets.rs` 编写覆盖行为覆盖表 §A 的全部集成测试：
   - `store_image_content_addressed_and_dedup`
   - `store_image_rejects_unsupported_and_doc_extensions`
   - `store_image_enforces_size_cap_without_global_mutation`
   - `load_image_returns_base64_data_url`
   - `load_image_and_doc_missing_return_not_found_error`
   - `resolve_path_rejects_cross_os_traversal_and_accepts_flat_names`
   - `store_file_reads_and_stores`
   - `store_doc_content_addressed_dedup_ext_and_cap`
   - `load_doc_bytes_guards_traversal_missing_and_cap`
   - `bounded_read_stops_at_max_plus_one_and_rejects_non_regular_file`（向磁盘写入超限文件验证 `store_file_with_max` / `load_image_data_url_with_max` / `store_doc_file_with_max` / `load_doc_bytes_with_max` 均返回 `Oversize`；在路径处放置目录验证全部四入口均返回 `AssetsError::NotRegularFile`，Unix 另用 `libc::mkfifo` 在临时目录创建 FIFO 验证同样结果）
   - `managed_asset_load_and_dedup_reject_links`（在临时资产目录为图片和文档各创建一个指向目录外合成文件的、合法名称的链接。分别断言两个加载入口和两个 `store_*` 去重分支返回错误、链接及源文件保留、零 `.tmp` 残留。同时验证显式传给 `store_file` / `store_doc_file` 的链接能按其普通文件目标导入。）

两项真实链接测试在 Unix 用 `std::os::unix::fs::symlink`，Windows 用 `std::os::windows::fs::symlink_file`。Windows 仅在创建 fixture 返回权限不足（原生错误 `1314`）时记录跳过，其他 fixture 错误直接失败。用 `std::io::Write` 直接向标准错误流写一行用例名与实测结果或跳过原因，使默认 CI 测试日志也能区分两种结果。Windows 总是运行 `managed_windows_open_uses_reparse_point_flag_and_rejects_reparse_metadata` 单测，针对生产打开选项使用的 flags 和生产元数据判定函数，断言打开带 `FILE_FLAG_OPEN_REPARSE_POINT`，且带 `FILE_ATTRIBUTE_REPARSE_POINT` 的普通文件元数据被拒绝。

- [ ] **Step 2: 运行测试确认失败（RED）**

```sh
cargo test -p arbitrate-state --locked --lib assets::tests
cargo test -p arbitrate-state --locked --test assets
```
Expected: FAIL（`not yet implemented`）。

- [ ] **Step 3: 实现 `crates/arbitrate-state/src/assets.rs`**

关键实现细节：
- **普通文件有界读取**：两个 `load_*` 入口和 `store_bytes` 的去重走同一个托管条目打开流程。`dir` 是调用者提供的资产目录，`resolve_path` 只拼接已校验的单个文件名。显式传给 `store_file` / `store_doc_file` 的源路径走普通源文件打开流程，允许链接解析到普通文件。两类路径均校验打开后的句柄类型，读取时同时校验句柄长度并设置 `take(max + 1)` 上限。
  - 托管条目先用 `symlink_metadata` 检查最终组件，拒绝符号链接、Windows 重解析点及其他非普通文件。Unix 打开使用 `O_NONBLOCK | O_NOFOLLOW`，以 `ELOOP` 表示的最终组件链接映射为 `NotRegularFile`。Windows 打开使用 `FILE_FLAG_OPEN_REPARSE_POINT`，从返回的文件句柄用 `MetadataExt::file_attributes()` 拒绝 `FILE_ATTRIBUTE_REPARSE_POINT` 并确认是普通文件。Windows 若打开失败，返回对应 I/O 错误。路径检查和打开之间即使发生替换，也不得通过跟随链接读取或判定去重成功。
  - 显式源路径用 `metadata` 预检普通文件，Unix 打开保留 `O_NONBLOCK`，避免被替换成 FIFO 时挂起。两种策略的真实打开与测试注入走同一私有实现。
  ```rust
  pub(crate) fn read_bounded_from_reader<R: Read>(
      reader: R,
      kind: &'static str,
      max_bytes: usize,
  ) -> Result<Vec<u8>, AssetsError> {
      let limit = (max_bytes as u64).saturating_add(1);
      let mut buf = Vec::new();
      reader
          .take(limit)
          .read_to_end(&mut buf)
          .map_err(|source| AssetsError::Io {
              path: PathBuf::new(),
              source,
          })?;
      if buf.len() > max_bytes {
          return Err(AssetsError::Oversize {
              kind,
              size: buf.len(),
              max: max_bytes,
          });
      }
      Ok(buf)
  }

  // 调用方已按托管条目或显式源路径规则打开并校验该句柄。
  fn read_bounded_asset(
      file: std::fs::File,
      path: &Path,
      kind: &'static str,
      max_bytes: usize,
  ) -> Result<Vec<u8>, AssetsError> {
      let meta = file.metadata().map_err(|source| AssetsError::Io {
          path: path.to_path_buf(),
          source,
      })?;
      if meta.len() > max_bytes as u64 {
          return Err(AssetsError::Oversize {
              kind,
              size: usize::try_from(meta.len()).unwrap_or(usize::MAX),
              max: max_bytes,
          });
      }
      read_bounded_from_reader(file, kind, max_bytes).map_err(|err| match err {
          AssetsError::Io { source, .. } => AssetsError::Io {
              path: path.to_path_buf(),
              source,
          },
          other => other,
      })
  }
  ```
- 跨 OS 资产名守卫 `resolve_path`：拒绝空串、`.`、`..`、包含 `..`/`/`/`\`/`\0`/`:` 及非单一 `Component::Normal(asset)`。
- `store_bytes`：计算 `sha256[:6]` 12 位小写 hex + 小写扩展名。仅托管打开并验证实际句柄成功时返回去重。明确缺失时通过 `ensure_dir_0700(dir)` + `write_atomic_0600(&dst, data)` 发布。非法条目或其他 I/O 错误直接返回，加载入口将条目缺失映射为 `AssetsError::NotFound`。

- [ ] **Step 4: 运行格式、Clippy 与测试验证（GREEN）**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings
cargo test -p arbitrate-state --locked --lib assets::tests -- --show-output
cargo test -p arbitrate-state --locked --test assets -- --show-output
cargo test --locked --test dependency_graph -- -q
```

Expected: 全部单元与集成测试通过，零格式与 Clippy 警告。

- [ ] **Step 5: 提交 Task 2**

```sh
git add Cargo.lock crates/arbitrate-state/Cargo.toml crates/arbitrate-state/src/assets.rs crates/arbitrate-state/tests/assets.rs crates/arbitrate-state/src/lib.rs
git commit -m "feat(state): 实现项目级内容寻址图片与文档资产库"
```

---

### Task 3: `arbitrate-state::session` 领域模型、规范 ID 校验、磁盘 DTO 与 `repair`/`fork`

**Files:**
- Create: `crates/arbitrate-state/src/session/mod.rs`
- Create: `crates/arbitrate-state/src/session/model.rs`
- Modify: `crates/arbitrate-state/src/lib.rs`

**Interfaces:**
- Consumes: `arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall, Usage}`、`crate::atomic::{format_compact_utc, random_bytes_8, unix_now_secs}`
- Produces:
  - `pub const SCHEMA_VERSION: u32 = 1;`
  - `pub const ENV_SESSIONS_DIR: &str = "SEEK_SESSIONS_DIR";`
  - `pub const EMPTY_TOOL_CONTENT_PLACEHOLDER: &str = "(no output)";`
  - `pub enum SessionError`（含 `InvalidId(String)`、`EmptyPath`、`InvalidDestination { path: PathBuf }`、`InvalidTimestamp { unix_secs: i64 }`、`Entropy(io::Error)`、`AppendRecoveryRequired { id: String }`、`Locked { id: String }`、`AlreadyExists { id: String }`、`NotFound { path: PathBuf }`、`UnsupportedSchemaVersion { found: u32 }`、`HeaderIdMismatch { expected: String, found: String }`、`InvalidHeader(String)`、`InvalidMessage { line: usize, reason: String }`、`CommittedCountOutOfBounds { committed: usize, actual: usize }`、`CorruptTail { line: usize, reason: String }`、`InvalidPagination { offset: usize, limit: usize }`、`Paths(PathsError)`、`Io { path: PathBuf, source: io::Error }`）
  - `pub fn validate_id(id: &str) -> Result<(), SessionError>`（严格校验 32 字符 `YYYYMMDD-HHMMSS-<16 lowercase hex>`，含日历/时钟边界校验，天然排除路径分隔符、点号、大小写歧义与全部 Windows 保留设备名）
  - `pub fn generate_id() -> Result<String, SessionError>`
  - `pub fn generate_id_at(unix_secs: i64) -> Result<String, SessionError>`
  - `pub fn generate_id_with_bytes(unix_secs: i64, random: [u8; 8]) -> Result<String, SessionError>`
  - `pub struct SessionHeader`（精确 18 字段，对齐 `docs/m2-state-schema.md` §2.2，不含 `messages`）
  - `pub struct Session`（包含 18 个 header 字段与 `pub messages: Vec<Message>`，提供 `new`、`from_parts`、`to_header`、`touch`、`repair(&mut self) -> usize`、`fork(&self) -> Result<Session, SessionError>` 与 `fork_at(&self, now_unix: i64) -> Result<Session, SessionError>`）
  - `Session::new_at(model: &str, cwd: &str, system_prompt: &str, yolo: bool, plan: bool, now_unix: i64) -> Result<Session, SessionError>`（用该秒生成 ID，同时初始化创建与更新时间）
  - `pub struct SessionInfo`（`id`, `created_at`, `updated_at`, `model`, `turns`, `tool_calls`, `parent_id`, `cwd`, `cumulative_cost_usd`）
  - `pub struct DiskMessage`, `pub struct DiskToolCall`, `pub struct DiskImageRef`, `pub struct DiskFileRef`（严格遵循 `docs/m2-state-schema.md` §2.3/§2.4，无 `schema_version`、`index`、`ImagePart::url`）

- [ ] **Step 1: 创建 `session/mod.rs`、`session/model.rs` 骨架与单元测试（RED）**

在 `crates/arbitrate-state/src/lib.rs` 导出 `pub mod session;`；在 `session/mod.rs` 与 `session/model.rs` 编写以下单元测试：
- `generate_id_format_sortable_unique_and_propagates_entropy_error`（32 字符、`YYYYMMDD-HHMMSS-<16 lowercase hex>`、同秒 500 次唯一、按秒字典序递增；通过内部 `generate_id_with_rng` 注入失败熵源断言返回 `Err(SessionError::Entropy(_))`）
- `validate_id_enforces_canonical_format_and_rejects_traversal_and_reserved_names`（拒空串、路径分隔符、Windows 保留名、大写 hex、短后缀、非法时分秒、`20260231` 和非闰年 `20230229`。接受 `20260121` 及闰年 `20240229` 的完整 ID）。生成器以超出四位年份的 epoch 秒调用时断言 `InvalidTimestamp`，通过单独的失败熵源断言 `Entropy`。
- `header_serde_requires_schema_version_id_timestamps_and_committed_count`（缺 `schema_version`、`id`、`created_at`、`updated_at` 或 `committed_message_count` 均解析失败；非 `1` 版本返回 `UnsupportedSchemaVersion`；非有限 `cumulative_cost_usd` 报错；空可选字段省略；不含 `messages` 键）
- `disk_message_roundtrip_strips_transient_fields_and_validates_required`（`ToolCall.index` 恢复为 `None`、`ImagePart.url` 不落盘、`DiskFileRef` 四元组完整保留且 `expires_at == 0` 省略；空 `role`、空 `DiskToolCall.id`/`.name`、空 `DiskImageRef.asset` 均报错；消息行不含 `schema_version`）
- `repair_drops_trailing_orphan_tool_calls`
- `repair_leaves_valid_history_alone`
- `repair_preserves_later_valid_batch_when_earlier_batch_has_orphan`（前一组助手调用没有工具结果，后一组调用与结果完整。断言修复丢弃数为 0，完整消息序列保持一致）
- `repair_partial_multi_call_still_counts_as_orphan`
- `repair_backfills_empty_tool_content`
- `repair_backfill_does_not_touch_other_roles`
- `repair_happy_path_no_tool_calls_anywhere`
- `fork_creates_new_id_parent_link_resets_counters_and_deep_copies`

- [ ] **Step 2: 运行测试确认失败（RED）**

Run: `cargo test -p arbitrate-state --locked --lib session::`
Expected: FAIL（`not yet implemented`）。

- [ ] **Step 3: 实现 `session/mod.rs` 与 `session/model.rs`**

关键实现要点：
- **严格规范 ID 校验 `validate_id(id: &str)`**：
  ```rust
  pub fn validate_id(id: &str) -> Result<(), SessionError> {
      let bytes = id.as_bytes();
      if bytes.len() != 32 || bytes[8] != b'-' || bytes[15] != b'-' {
          return Err(SessionError::InvalidId(id.to_string()));
      }
      let digits_ok = bytes[0..8].iter().all(u8::is_ascii_digit)
          && bytes[9..15].iter().all(u8::is_ascii_digit);
      let hex_ok = bytes[16..32]
          .iter()
          .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
      if !digits_ok || !hex_ok {
          return Err(SessionError::InvalidId(id.to_string()));
      }
      let year: u32 = id[0..4].parse().unwrap_or(0);
      let month: u32 = id[4..6].parse().unwrap_or(0);
      let day: u32 = id[6..8].parse().unwrap_or(0);
      let hour: u32 = id[9..11].parse().unwrap_or(99);
      let minute: u32 = id[11..13].parse().unwrap_or(99);
      let second: u32 = id[13..15].parse().unwrap_or(99);
      let leap = year.is_multiple_of(4)
          && (!year.is_multiple_of(100) || year.is_multiple_of(400));
      let days_in_month = match month {
          1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
          4 | 6 | 9 | 11 => 30,
          2 if leap => 29,
          2 => 28,
          _ => 0,
      };
      if !(1..=days_in_month).contains(&day) || hour > 23 || minute > 59 || second > 59 {
          return Err(SessionError::InvalidId(id.to_string()));
      }
      Ok(())
  }
  ```
- `SessionHeader::validate(&self, expected_id: Option<&str>)`：检查 `schema_version == SCHEMA_VERSION`、`validate_id(&self.id)`、可选 `expected_id` 一致性、`cumulative_cost_usd.is_finite()`。
- `DiskMessage::validate(line: usize)`：检查 `!role.is_empty()`、每个 `DiskToolCall` 的 `id`/`name` 非空、每个 `DiskImageRef` 的 `asset` 非空。
- `generate_id_with_bytes` 将紧凑时间格式化失败映射为 `InvalidTimestamp { unix_secs }`。`generate_id_with_rng` 将系统熵源错误映射为 `Entropy`。
- `Session::repair(&mut self) -> usize`：先将空工具结果回填为 `EMPTY_TOOL_CONTENT_PLACEHOLDER`，然后只检查最近一条含 `tool_calls` 的 assistant 消息。检查该消息之后的工具结果是否覆盖它的全部调用 ID。全部匹配或没有工具调用时立即返回 `0`；只有最近一组存在未匹配调用时才从该组起裁剪尾段，并将 `committed_message_count` 收窄到剩余消息数以内。

- [ ] **Step 4: 运行格式、Clippy 与测试验证（GREEN）**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings
cargo test -p arbitrate-state --locked --lib session:: -- -q
```

Expected: 全部单元测试通过，零格式与 Clippy 警告。

- [ ] **Step 5: 提交 Task 3**

```sh
git add crates/arbitrate-state/src/session/mod.rs crates/arbitrate-state/src/session/model.rs crates/arbitrate-state/src/lib.rs
git commit -m "feat(state): 实现 Session v1 领域模型、磁盘 DTO 与修复分叉逻辑"
```

---

### Task 4: `arbitrate-state::session::store` 单写者锁、四入口恢复矩阵与损坏/无盘验收

**Files:**
- Create: `crates/arbitrate-state/src/session/store.rs`
- Modify: `crates/arbitrate-state/src/session/mod.rs`
- Create: `crates/arbitrate-state/tests/session.rs`
- Create: `crates/arbitrate-state/tests/session_nosave.rs`
- Create: `crates/arbitrate-state/tests/corruption.rs`

**Interfaces:**
- Consumes: `crate::atomic::{ensure_dir_0700, unix_now_secs, write_atomic_0600}`、`super::model::*`、`arbitrate_core::paths::{Paths, home_from, project_id}`
- Produces:
  - `pub enum LoadWarning { UncommittedTailIgnored { complete_lines: usize }, UncommittedTailSkippedReadonly { complete_lines: usize, had_corrupt_or_truncated_tail: bool }, UncommittedTailTruncated { complete_lines: usize, had_corrupt_or_truncated_tail: bool } }`
  - `pub struct LoadOutcome { pub session: Session, pub warnings: Vec<LoadWarning> }`
  - `pub struct ResumeOutcome { pub writer: SessionWriter, pub warnings: Vec<LoadWarning> }`
  - `pub struct PageResult { pub raw_messages: Vec<String>, pub has_more: bool }`
  - `pub struct SessionLoadError { pub id: String, pub error: SessionError }`
  - `pub struct SessionMetadataMut<'a>`（仅暴露可安全修改的会话元数据字段：`model`/`yolo`/`plan`/`goal`/`cwd`/`system_prompt`/`turns`/`tool_calls`/`usage`/`cumulative_cost_usd`/`parent_id`/`effort`/`tools`；**禁止修改 `id`、`schema_version`、`created_at`、`committed_message_count` 与 `messages`**）
  - `pub struct Store`：
    - `pub fn resolve() -> Result<Self, SessionError>`（纯解析，零磁盘 I/O）
    - `pub fn resolve_from(seek_sessions_dir: Option<&str>, seek_home: Option<&str>, os_home: Option<&Path>) -> Result<Self, SessionError>`（纯解析，零磁盘 I/O）
    - `pub fn at(dir: impl Into<PathBuf>) -> Result<Self, SessionError>`（拒绝空路径，零磁盘 I/O）
    - `pub fn ensure_dir(&self) -> Result<(), SessionError>`
    - `pub fn dir(&self) -> &Path`
    - `pub fn create(&self, session: Session) -> Result<SessionWriter, SessionError>`
    - `pub fn open_for_resume(&self, id: &str) -> Result<ResumeOutcome, SessionError>`
    - `pub fn load(&self, id: &str) -> Result<LoadOutcome, SessionError>`
    - `pub fn load_committed_prefix_readonly(&self, id: &str) -> Result<LoadOutcome, SessionError>`
    - `pub fn load_header(&self, id: &str) -> Result<SessionHeader, SessionError>`
    - `pub fn read_messages_page(&self, id: &str, offset: usize, limit: usize) -> Result<PageResult, SessionError>`
    - `pub fn list(&self) -> Result<(Vec<SessionInfo>, Vec<SessionLoadError>), SessionError>`
    - `pub fn latest_id(&self) -> Result<Option<String>, SessionError>`（只读首行并选定最近会话，供持久化 `-continue` 随后调用 `open_for_resume`）
    - `pub fn latest(&self) -> Result<Option<LoadOutcome>, SessionError>`（选中 ID 后调用 `load`）
    - `pub fn latest_readonly(&self) -> Result<Option<LoadOutcome>, SessionError>`（选中 ID 后调用 `load_committed_prefix_readonly`，供无盘 `-continue`）
    - `pub fn list_project(&self, project_id: &str) -> Result<Vec<SessionInfo>, SessionError>`
  - `pub struct SessionWriter`（不可变绑定 `bound_id: String`、`jsonl_path: PathBuf` 与文件锁守卫）：
    - `pub fn id(&self) -> &str`
    - `pub fn path(&self) -> &Path`
    - `pub fn session(&self) -> &Session`
    - `pub fn update_metadata<F: FnOnce(SessionMetadataMut<'_>)>(&mut self, f: F)`
    - `pub fn set_last_predicted_next(&mut self, predicted_next: String) -> bool`
    - `pub fn repair(&mut self) -> usize`
    - `pub fn append_message(&mut self, msg: Message) -> Result<(), SessionError>`
    - `pub fn save_atomic(&mut self) -> Result<(), SessionError>`
    - `pub fn save_atomic_at(&mut self, now_unix: i64) -> Result<(), SessionError>`
  - 独立 transcript 读写：
    - `pub fn save_to(path: &Path, session: &mut Session) -> Result<(), SessionError>`（校验独立目标，持同级 `<filename>.lock` 写入。托管数据与锁目标返回 `InvalidDestination`）
    - `pub fn save_to_at(path: &Path, session: &mut Session, now_unix: i64) -> Result<(), SessionError>`
    - `pub fn load_from(path: &Path) -> Result<LoadOutcome, SessionError>`

- [ ] **Step 1: 编写 `session/store.rs` 存根与三大集成测试文件（RED）**

在 `crates/arbitrate-state/src/session/mod.rs` 挂载 `mod store; pub use store::*;`，先以 `todo!()` 占位，并编写三份完整集成测试文件。

1. **`crates/arbitrate-state/tests/session.rs`**：覆盖行为覆盖表 §B 的常规用例及下列七个并发、锁和边界用例。子进程仅选择指定 helper，且必须输出目标模式的成功标记。

```rust
use std::path::Path;

use arbitrate_core::types::Message;
use arbitrate_state::session::{Session, SessionError, Store, save_to, save_to_at};

#[path = "../../../tests/support/mod.rs"]
mod support;
use support::TempRoot;

fn user_msg(content: &str) -> Message {
    Message {
        role: "user".into(),
        content: content.into(),
        ..Message::default()
    }
}

fn assistant_msg(content: &str) -> Message {
    Message {
        role: "assistant".into(),
        ..user_msg(content)
    }
}

struct ChildGuard {
    child: Option<std::process::Child>,
}

impl ChildGuard {
    fn spawn(mut cmd: std::process::Command) -> Self {
        let child = cmd.spawn().expect("spawn lock helper child");
        Self { child: Some(child) }
    }

    fn wait_with_timeout(mut self, timeout: std::time::Duration) -> std::process::Output {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let status = self
                .child
                .as_mut()
                .expect("child present")
                .try_wait()
                .expect("try_wait child");
            match status {
                Some(_) => {
                    let child = self.child.take().expect("child present");
                    return child.wait_with_output().expect("collect child output");
                }
                None if std::time::Instant::now() >= deadline => {
                    if let Some(mut child) = self.child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    panic!("lock helper child timed out after {timeout:?}");
                }
                None => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run_lock_helper(
    dir: &Path,
    id: &str,
    mode: &str,
    timeout: std::time::Duration,
) -> std::process::Output {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(std::env::current_exe().expect("locate integration-test binary"));
    cmd.args(["--exact", "lock_helper_attempt_open_or_create", "--nocapture"])
        .env("ARBITRATE_TEST_LOCK_HELPER_DIR", dir)
        .env("ARBITRATE_TEST_LOCK_HELPER_ID", id)
        .env("ARBITRATE_TEST_LOCK_HELPER_MODE", mode)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = ChildGuard::spawn(cmd).wait_with_timeout(timeout);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let marker = format!("checked:{mode}");
    assert!(
        out.status.success() && stdout.lines().any(|line| line == marker),
        "mode={mode} stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn lock_helper_attempt_open_or_create() {
    let Some(dir) = std::env::var_os("ARBITRATE_TEST_LOCK_HELPER_DIR") else {
        return; // 非子进程模式直接跳过
    };
    let id = std::env::var("ARBITRATE_TEST_LOCK_HELPER_ID").expect("helper id");
    let mode = std::env::var("ARBITRATE_TEST_LOCK_HELPER_MODE").expect("helper mode");
    let store = Store::at(Path::new(&dir)).expect("store");
    match mode.as_str() {
        "open_locked" => {
            let err = store.open_for_resume(&id).err().expect("second resume must fail");
            assert!(matches!(err, SessionError::Locked { .. }), "got {err:?}");
        }
        "create_locked" => {
            let mut s = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
            s.id = id.clone();
            let err = store.create(s).err().expect("second create must fail");
            assert!(matches!(err, SessionError::Locked { .. }), "got {err:?}");
        }
        "save_to_reserved" => {
            let mut s = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
            s.id = id.clone();
            let target = Path::new(&dir).join(format!("{id}.jsonl"));
            let err = save_to(&target, &mut s).unwrap_err();
            assert!(matches!(err, SessionError::InvalidDestination { .. }), "got {err:?}");
        }
        "open_ok" => {
            let outcome = store.open_for_resume(&id).expect("resume after release");
            assert_eq!(outcome.writer.id(), id);
        }
        other => panic!("unknown helper mode: {other}"),
    }
    println!("\nchecked:{mode}");
}

#[test]
fn two_process_lock_contention_rejects_second_writer() {
    let tmp = TempRoot::new("session-lock-2proc");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-flash", "/tmp/proj", "sys", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("turn 1 in-flight")).unwrap();
    let jsonl_path = tmp.path.as_path().join(format!("{id}.jsonl"));
    let lock_path = tmp.path.as_path().join(format!("{id}.lock"));
    let before_bytes = std::fs::read(&jsonl_path).unwrap();

    // 两个托管写入口遇到正在使用的锁，独立保存拒绝托管目标。
    for mode in ["open_locked", "create_locked", "save_to_reserved"] {
        let out = run_lock_helper(tmp.path.as_path(), &id, mode, std::time::Duration::from_secs(5));
        assert!(out.status.success(), "mode={mode} stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(&jsonl_path).unwrap(), before_bytes, "mode={mode} mutated file");
    }

    writer.save_atomic_at(1_768_991_500).unwrap();
    drop(writer);
    // 释放写者后 <id>.lock 稳定保留不删除，且第二进程现可正常续作
    assert!(lock_path.exists(), "lock file must be preserved after drop");
    let out = run_lock_helper(tmp.path.as_path(), &id, "open_ok", std::time::Duration::from_secs(5));
    assert!(out.status.success(), "open_ok stderr={}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn save_to_rejects_managed_transcript_and_lock_destinations() {
    let tmp = TempRoot::new("session-saveto-lock");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-flash", "/tmp/proj", "sys", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("protected")).unwrap();
    writer.save_atomic_at(1_768_991_450).unwrap();
    let target = tmp.path.as_path().join(format!("{id}.jsonl"));
    let lock = tmp.path.as_path().join(format!("{id}.lock"));
    let before_bytes = std::fs::read(&target).unwrap();
    let lock_before = std::fs::read(&lock).unwrap();

    // 包括大小写及 Windows 尾随点号别名，所有受保留路径都提前拒绝。
    let mut intruder = Session::new_at("other-model", "/tmp/other", "", true, true, 1_768_991_999).unwrap();
    for name in [format!("{id}.jsonl"), format!("{id}.JSONL"), format!("{id}.lock"), format!("{id}.LOCK")] {
        let dest = tmp.path.as_path().join(name);
        assert!(matches!(save_to(&dest, &mut intruder), Err(SessionError::InvalidDestination { .. })));
        assert!(matches!(save_to_at(&dest, &mut intruder, 1_768_992_000), Err(SessionError::InvalidDestination { .. })));
    }
    #[cfg(windows)]
    for name in [format!("{id}.JSONL."), format!("{id}.LOCK ")] {
        let dest = tmp.path.as_path().join(name);
        assert!(matches!(save_to(&dest, &mut intruder), Err(SessionError::InvalidDestination { .. })));
    }
    assert_eq!(std::fs::read(&target).unwrap(), before_bytes);

    let out = run_lock_helper(tmp.path.as_path(), &id, "save_to_reserved", std::time::Duration::from_secs(5));
    assert!(out.status.success());
    drop(writer);
    // 释放锁后，另一个 ID 的会话也不能覆盖原有托管记录。
    assert!(matches!(save_to(&target, &mut intruder), Err(SessionError::InvalidDestination { .. })));
    assert_eq!(std::fs::read(&target).unwrap(), before_bytes);
    assert_eq!(std::fs::read(&lock).unwrap(), lock_before);
}

#[test]
fn create_same_id_locked_and_already_exists_preserves_bytes() {
    let tmp = TempRoot::new("session-create-same-id");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-flash", "/tmp/proj", "sys", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let writer = store.create(sess.clone()).unwrap();
    // 首行已原子发布，无锁 load / load_header 立即可读
    assert_eq!(store.load_header(&id).unwrap().id, id);
    assert_eq!(store.load(&id).unwrap().session.committed_message_count, 0);
    let jsonl_path = tmp.path.as_path().join(format!("{id}.jsonl"));
    let original_bytes = std::fs::read(&jsonl_path).unwrap();

    // ① 持锁期间第二写者 create() 返回 Locked
    let out = run_lock_helper(tmp.path.as_path(), &id, "create_locked", std::time::Duration::from_secs(5));
    assert!(out.status.success());
    assert_eq!(std::fs::read(&jsonl_path).unwrap(), original_bytes);

    // ② 释放锁后同 ID 再次 create() 返回 AlreadyExists 且原文件字节保持不变
    drop(writer);
    let mut duplicate = Session::new_at("other", "/other", "", true, false, 1_768_991_999).unwrap();
    duplicate.id = id.clone();
    assert!(matches!(store.create(duplicate), Err(SessionError::AlreadyExists { .. })));
    assert_eq!(std::fs::read(&jsonl_path).unwrap(), original_bytes);
}

#[test]
fn open_for_resume_before_line1_published_returns_locked() {
    let tmp = TempRoot::new("session-pre-publish-race");
    let store = Store::at(tmp.path.as_path()).unwrap();
    store.ensure_dir().unwrap();
    let id = "20260121-103045-0123456789abcdef";
    let lock_path = tmp.path.as_path().join(format!("{id}.lock"));
    // 模拟创建者已取得 <id>.lock 但尚未 rename 发布 <id>.jsonl 的窗口
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock_file.try_lock().unwrap();
    assert!(!tmp.path.as_path().join(format!("{id}.jsonl")).exists());

    let out = run_lock_helper(tmp.path.as_path(), id, "open_locked", std::time::Duration::from_secs(5));
    assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
    drop(lock_file);
    // 锁释放且首行从未发布时返回 NotFound
    assert!(matches!(store.open_for_resume(id), Err(SessionError::NotFound { .. })));
}

#[test]
fn lock_io_error_is_not_misreported_as_locked() {
    let tmp = TempRoot::new("session-lock-io");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let session = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445)
        .unwrap();
    let id = session.id.clone();
    let lock_path = tmp.path.join(format!("{id}.lock"));
    std::fs::create_dir(&lock_path).unwrap();
    for err in [
        store.create(session).err().expect("lock I/O failure"),
        store.open_for_resume(&id).err().expect("lock I/O failure"),
    ] {
        let SessionError::Io { path, .. } = err else {
            panic!("expected lock I/O error, got {err:?}");
        };
        assert_eq!(path.canonicalize().unwrap(), lock_path.canonicalize().unwrap());
    }
    assert!(lock_path.is_dir());
    assert!(!tmp.path.join(format!("{id}.jsonl")).exists());
}

#[test]
fn open_for_resume_normalizes_missing_trailing_newline_before_append() {
    let tmp = TempRoot::new("session-missing-eol-resume");
    let store = Store::at(tmp.path.as_path()).unwrap();
    // 场景 A：仅首行（committed=0）且缺尾部 '\n'
    let s0 = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
    let id0 = s0.id.clone();
    drop(store.create(s0).unwrap());
    let p0 = tmp.path.as_path().join(format!("{id0}.jsonl"));
    let raw0 = std::fs::read_to_string(&p0).unwrap();
    std::fs::write(&p0, raw0.trim_end_matches('\n')).unwrap();
    let mut w0 = store.open_for_resume(&id0).unwrap().writer;
    w0.append_message(user_msg("after header without eol")).unwrap();
    let page0 = store.read_messages_page(&id0, 0, 10).unwrap();
    assert_eq!(page0.raw_messages.len(), 1);
    w0.save_atomic_at(1_768_991_460).unwrap();
    drop(w0);
    assert_eq!(store.load(&id0).unwrap().session.messages.len(), 1);

    // 场景 B：有已提交消息（committed=1）且最后一条消息缺尾部 '\n'
    let s1 = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
    let id1 = s1.id.clone();
    let mut w1 = store.create(s1).unwrap();
    w1.append_message(user_msg("first")).unwrap();
    w1.save_atomic_at(1_768_991_450).unwrap();
    drop(w1);
    let p1 = tmp.path.as_path().join(format!("{id1}.jsonl"));
    let raw1 = std::fs::read_to_string(&p1).unwrap();
    std::fs::write(&p1, raw1.trim_end_matches('\n')).unwrap();
    let mut w1 = store.open_for_resume(&id1).unwrap().writer;
    w1.append_message(assistant_msg("second")).unwrap();
    let page1 = store.read_messages_page(&id1, 0, 10).unwrap();
    assert_eq!(page1.raw_messages.len(), 2);
    w1.save_atomic_at(1_768_991_470).unwrap();
    drop(w1);
    let loaded = store.load(&id1).unwrap();
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.session.messages.len(), 2);
    assert_eq!(loaded.session.messages[1].content, "second");
}

#[test]
fn multi_turn_save_atomic_and_reopen_per_append_visibility() {
    let tmp = TempRoot::new("session-multi-turn");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-flash", "/tmp/proj", "sys", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();

    // Turn 1
    writer.append_message(user_msg("turn 1 user")).unwrap();
    writer.append_message(assistant_msg("turn 1 assistant")).unwrap();
    writer.update_metadata(|m| {
        *m.turns = 1;
        *m.cumulative_cost_usd = 0.0125;
    });
    writer.save_atomic_at(1_768_991_500).unwrap();

    // Turn 2: save_atomic 后按次重开追加，无锁 read_messages_page 必须立即可见 Turn 2 消息
    writer.append_message(user_msg("turn 2 user")).unwrap();
    let page = store.read_messages_page(&id, 0, 10).unwrap();
    assert_eq!(page.raw_messages.len(), 3);
    assert!(page.raw_messages[2].contains("turn 2 user"));

    writer.append_message(assistant_msg("turn 2 assistant")).unwrap();
    writer.update_metadata(|m| {
        *m.turns = 2;
        *m.cumulative_cost_usd = 0.025;
    });
    writer.save_atomic_at(1_768_991_600).unwrap();
    drop(writer);

    // 重启后 load 与 open_for_resume 均完整恢复两轮全部 4 条消息与锁定成本
    let loaded = store.load(&id).unwrap();
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.session.messages.len(), 4);
    assert_eq!(loaded.session.turns, 2);
    assert!((loaded.session.cumulative_cost_usd - 0.025).abs() < 1e-12);
    let resumed = store.open_for_resume(&id).unwrap();
    assert!(resumed.warnings.is_empty());
    assert_eq!(resumed.writer.session().messages.len(), 4);
}
```

2. **`crates/arbitrate-state/tests/session_nosave.rs`**：覆盖 `docs/m2-test-matrix.md` `#2` 的 state 层验收。`nosave_uncreated_dirs_stay_none` 与 `nosave_readonly_resume_with_torn_tail_makes_zero_disk_writes` 用 `tests/support/mod.rs` 的 `snapshot_tree` 或等价 helper 对目录树、空目录、`.lock` 和原始字节做前后全等断言。`latest_with_torn_tail_keeps_selected_id_across_read_modes` 预置两个无 `.lock` 的合成会话，使较新的 `updated_at` 属于创建时间更早的会话，仅给它追加未提交的截断半行。断言 `latest_id` 选中该 ID，`latest` 返回 `CorruptTail`，`latest_readonly` 返回该 ID、已提交前缀和 `UncommittedTailSkippedReadonly`（损坏标记为 `true`），这些操作前后快照全等。再用 `latest_id` 结果调用 `open_for_resume`，断言续作同一 ID、返回截断告警且只清除该会话未提交尾段，在持久化续作时创建并保留该 ID 的 `.lock`，另一份会话的字节保持原样。
3. **`crates/arbitrate-state/tests/corruption.rs`**：逐格覆盖 `docs/m2-state-schema.md` §2.6 的四入口矩阵。追加两组分页 fixture。第一组在已提交前缀的请求窗口之外写入完整坏行或截断半行，断言分页仍硬报错。第二组在合法已提交前缀后分别写入有效 JSON 且缺 LF、截断半行及换行结束的空白坏行，断言分页分别可见、跳过及硬报错。只读入口和恢复失败保持文件字节原样，成功恢复仅截断未提交尾段并按需补 LF。
4. **`crates/arbitrate-state/src/session/store.rs` 单元测试**：通过私有注入点验证写入失败，公开 API 保持不变。
   - `save_atomic_failure_preserves_committed_generation_and_allows_retry`：先提交第一轮，然后追加一条消息。使下一次原子替换返回 I/O 错误，断言磁盘字节、内存 `updated_at` 和 `committed_message_count` 保持原值。再次保存成功后，断言磁盘与内存同时更新到第二次提交。
   - `save_to_failure_preserves_input_header_and_destination`：给独立 transcript 预置合法内容，注入替换失败，断言目标文件字节及调用者的提交计数和时间保持原值，再验证重试成功。
   - `partial_append_blocks_retry_until_atomic_rewrite`：用真实临时文件写入失败消息的一部分后注入 I/O 错误。断言失败消息未加入内存，重复追加返回 `AppendRecoveryRequired` 且未写入任何字节。成功重写内存中的有效消息后，再次追加并保存，重开验证失败残行消失且重试的消息只出现一次。
   - `agent_end_prediction_is_persisted_by_second_atomic_save`：先完成一轮提交，再更新最后一条 assistant 的 `predicted_next`。第二次保存前磁盘内容保持第一轮快照。再次保存并重开后预测值可读，消息条数、轮次、用量和锁定成本保持上一轮的值。
5. **`crates/arbitrate-state/tests/session.rs::fork_requires_initial_commit_before_append`**：从已提交的父会话分叉。`create` 后子文件只有首行，分页无消息。首次保存前追加返回 `AppendRecoveryRequired`，子文件字节和内存历史保持原样。首次保存成功后追加一条消息，分页按继承历史、新消息的顺序返回。再提交并重开，断言顺序和 `parent_id` 保留，父会话字节不变。

- [ ] **Step 2: 运行测试确认失败（RED）**

```sh
cargo test -p arbitrate-state --locked --test session --test session_nosave --test corruption
```

Expected: FAIL（`not yet implemented`）。

- [ ] **Step 3: 实现 `crates/arbitrate-state/src/session/store.rs`**

关键实现细节：
- **托管写入与独立 transcript 使用不同入口**：
  - `Store` 只用校验通过的规范 ID 构造 `<id>.jsonl` 与 `<id>.lock`。在 `create` / `open_for_resume` 成功时将写者路径固定为绝对路径，避免后续工作目录变化影响写入。`create` 校验首行、持锁判重并发布 `committed_message_count = 0` 的首行。若初始化的会话已有消息（含分叉历史），保留其内存历史，并从创建时标记需先保存；首次 `save_atomic_at` 成功后才解除追加限制。`load_from` 的独立 transcript 可使用任意合法文件名，仍须校验首行 ID 的格式。
  - `save_to` / `save_to_at` 校验独立目标后才创建目录或锁文件。拒绝没有文件名的路径、保留的 `.lock` 后缀和「规范 ID + `.jsonl`」文件名。保留名检查对 ASCII 大小写不敏感，托管 ID 检查使用转换为小写后的 stem。Windows 拒绝尾随 ASCII 点或空格以及流名称语法。对已存在目标先用 `symlink_metadata` 拒绝符号链接和非普通文件，再对 `canonicalize` 返回的实际文件名重复保留名检查，以覆盖短文件名等别名。仅将 `NotFound` 视为目标不存在，其他错误保留为 `SessionError::Io`。以上拒绝使用 `InvalidDestination { path }`，大小写或别名处理失败后不允许回退为任意路径写入。
  - 独立目标校验后，用实际父目录与实际文件名生成数据路径及同级 `<filename>.lock`，保留现有 `.lock` 文件，在持锁状态下重新确认数据目标仍满足独立写入规则，再原子发布。既有目标的硬链接数必须为 `1`，多硬链接文件返回 `InvalidDestination`。独立写入测试以 `nested/transcript.jsonl` 为成功样例，托管 `<id>.jsonl`、大小写别名、指向托管会话的硬链接及 `.lock` 为拒绝样例。
  - `acquire_session_lock(id, lock_path, create)` 使用 `read(true).write(true).create(create).truncate(false)`，Unix 设 `.mode(0o600)`。仅 `TryLockError::WouldBlock` 映射为 `Locked`，其他 I/O 错误保留原始错误与路径。锁守卫在 `drop` 时显式解锁并保留锁文件。Unix 回归用例保留同一文件描述的副本，验证写者释放后可立即续作。
- **最近会话选取**：`list` 和 `latest_id` 以 `load_header` 验证规范文件名、首行版本、ID 和元数据，候选只看首行，不读取消息尾段。`list` 汇集首行错误，按 `updated_at` 降序、同秒按 ID 升序稳定排列。`latest_id` 选取第一个合法首行的 ID；会话目录不存在或没有合法候选返回 `Ok(None)`，其他目录读取错误照常返回。`latest`、`latest_readonly` 与持久化续作均对选定 ID 使用各自读取入口，传播该入口的结果或错误，不因该会话消息损坏而回退到其他 ID。
- **`open_for_resume` 发布前争用防竞态 + 尾换行规范化**：
  1. `validate_id(id)?`。
  2. 先尝试以 `create = false` 打开并 `try_lock` `<id>.lock`：
     - 若返回 `WouldBlock` → 立即返 `Err(SessionError::Locked { id })`（覆盖创建者持锁但首行尚未发布的窗口）；
     - 若返回 `Ok(lock)`，持锁以可返回 I/O 错误的方式读取 `<id>.jsonl`，仅缺文件时返 `NotFound`，其余错误保留为 `Io`。
     - 若打开 `.lock` 报 `NotFound`，用 `try_exists()` 检查 `<id>.jsonl`。不存在直接返 `NotFound`，存在则以 `create = true` 获取 `<id>.lock`，再持锁读取数据文件。存在性检查的 I/O 错误保留原样。
  3. 持锁读取 `<id>.jsonl` 全部字节并执行 `ResumeTruncate` 解析：
     - 有未提交尾段时，仅保留已验证的原始首行与已提交记录的字节，原子截断尾段并在必要时补 LF。保留 `header.updated_at`、原格式和同版本扩展字段。返回 `UncommittedTailTruncated`，其中 `complete_lines` 统计尾段中可解析为完整合法消息的行数，含缺少末尾 LF 的完整合法消息。损坏标记表示还存在坏行或截断行。四入口测试对照同一条合法末条有无 LF 的行为。
     - 没有未提交尾段、合法首行或末条已提交记录缺末尾 LF 时，仅原子补 LF，不发尾段告警。只读入口不补 LF。分页验证全体已提交记录。末条未提交记录缺 LF 时，完整合法消息仍可见，只有因 EOF 解析未完成的 JSON 可跳过。换行结束的空白、其他语法错误或非法消息 DTO 均报错。
- **`SessionWriter` 不可变身份与失败边界**：
  - 内部持 `bound_id: String`、绝对 `jsonl_path: PathBuf`、`session: Session`、文件锁守卫及是否需要重写的标记。不暴露 `&mut Session`。首次发布时若内存已有消息，以及 `repair` 改变内存消息或追加中途失败时，统一用标记表示需先原子保存。追加入口在打开文件前检查标记，返回 `AppendRecoveryRequired` 并保持磁盘与内存不变。`repair` 保留旧提交计数。`set_last_predicted_next` 只改最后一条 assistant 消息，按 `AgentEnd` 的单独提交写入。
  - `append_message` 先校验并序列化 `DiskMessage` 为一行 JSON 加 LF。按路径重开并完成 `write_all` 与 `flush` 后才将消息加入内存，不改变提交计数。打开失败或 DTO 错误不写字节；写入或刷新失败时保留原 I/O 错，并标记需重写，后续追加立即返回 `AppendRecoveryRequired`。持锁成功 `save_atomic_at` 可用有效内存消息重写并清除标记；也可释放写者，经 `open_for_resume` 从已提交前缀恢复再重试。
  - `save_atomic_at` 持锁校验绑定 ID、版本、有限成本与所有待写消息，在暂存首行写入新 `updated_at` 和 `committed_message_count = messages.len()`，再序列化完整快照。仅在 `write_atomic_0600` 成功后更新内存中这两个字段并清除需重写标记。`save_to_at` 在其独立目标锁内使用相同的先暂存、后发布规则。测试通过私有 `Write` / 原子发布回调注入错误，公开方法使用真实 I/O。失败后调用方先处理错误，再决定当前轮次是否提交或重试。

- [ ] **Step 4: 运行格式、Clippy 与全部 `arbitrate-state` 测试验证（GREEN）**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings
cargo test -p arbitrate-state --locked -- -q
```

Expected: `arbitrate-state` 全部单元与集成测试（`contracts`、`assets`、`session`、`session_nosave`、`corruption`）通过，零格式与 Clippy 警告。

- [ ] **Step 5: 提交 Task 4**

```sh
git add crates/arbitrate-state/src/session/store.rs crates/arbitrate-state/src/session/mod.rs crates/arbitrate-state/tests/session.rs crates/arbitrate-state/tests/session_nosave.rs crates/arbitrate-state/tests/corruption.rs
git commit -m "feat(state): 实现单写者 SessionWriter、四入口恢复矩阵与损坏验收"
```

---

### Task 5: `arbitrate-surfaces::sessionexport` 确定性 Markdown 渲染

**Files:**
- Modify: `crates/arbitrate-surfaces/Cargo.toml`
- Modify: `Cargo.lock`（仅刷新本地 workspace 依赖边，零新增第三方 crate）
- Modify: `crates/arbitrate-surfaces/src/lib.rs`
- Create: `crates/arbitrate-surfaces/src/sessionexport.rs`
- Create: `crates/arbitrate-surfaces/tests/sessionexport.rs`

**Interfaces:**
- Consumes: `arbitrate_core::types::{FilePart, ImagePart, Message}`、`arbitrate_state::atomic::format_rfc3339_utc`、`arbitrate_state::session::Session`、`serde_json::Value`
- Produces:
  - `pub fn render(sess: &Session) -> String`
  - `pub fn render_opt(sess: Option<&Session>) -> String`

- [ ] **Step 1: 为 `arbitrate-surfaces` 配置最小依赖并刷新 `Cargo.lock`**

修改 `crates/arbitrate-surfaces/Cargo.toml`：
```toml
[package]
name = "arbitrate-surfaces"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
arbitrate-core = { workspace = true }
arbitrate-state = { workspace = true }
serde_json = { workspace = true }
```

运行 `cargo metadata --format-version 1 > /dev/null` 刷新 `Cargo.lock`（核对 `git diff Cargo.lock` 确认仅更新 `arbitrate-surfaces` 本地依赖边、零新增第三方 crate），并立即验证 `cargo test --locked --test dependency_graph -- -q` 通过。

- [ ] **Step 2: 编写 `sessionexport.rs` 骨架与集成测试 `crates/arbitrate-surfaces/tests/sessionexport.rs`（RED）**

在 `crates/arbitrate-surfaces/src/lib.rs` 导出 `pub mod sessionexport;`，在 `crates/arbitrate-surfaces/tests/sessionexport.rs` 编写覆盖行为覆盖表 §C 全部 11 项测试：
- `render_multi_turn_role_sections_and_metadata`
- `render_tool_calls_and_results_folded`（验证无效 JSON、非对象 JSON（含 `null`、数组、标量）及空对象保留 trim 后的原文并遵守 160 字符上限，纯空白不显示参数）
- `render_structured_tool_args_exact_fixture`（小型精确输出 fixture：用两次调用分别承载三个键，例如 `{"string":"原文","number":42,"bool":true}` 与 `{"object":{"b":2,"a":1},"null":null,"array":["a","b"]}`，让六种值均进入前三键，再断言完整 Markdown 输出逐字符相等，锁定 `BTreeMap` 键序与紧凑 JSON 渲染契约）
- `render_tool_args_line_breaks_exact_fixture`：依次输入对象 JSON `{"z":0,"b0":1,"b\ra\n":"乙\r\n丙\n丁\r戊"}`、原始无效参数 `"  raw\r\nnext\nlast\rfin  "` 和多行非对象 JSON `"  [\r\n  1\r\n]  "`（后两个是 Rust 字符串字面量）。精确比对三条连续 Markdown 调用行，每条只有行尾的 LF。对象同时验证按原始解码键排序。

  ```text
  - **object_args** · `b\ra\n=乙\r\n丙\n丁\r戊 b0=1 z=0`
  - **raw_args** · `raw\r\nnext\nlast\rfin`
  - **array_args** · `[\r\n  1\r\n]`
  ```

- `render_argument_folding_bounds`：同时验证转义发生在截断前。解码字符串值以 57 个 `字` 加 CRLF 和 `尾` 构造，断言输出 57 个 `字` 加可见的 `\r…`，共 60 字符。原文回退用 157 个 `字` 构造同类断言，共 160 字符。
- `render_image_and_file_placeholders_without_inlining`（有效图片 `data:` URL 仅输出 `*[image: (inline data: image/png)]*`，另测前导 ASCII 空白与大小写混用的 scheme。`data:,raw`、缺逗号、非法 MIME 均输出 `*[image: (inline data)]*`，且原始载荷标记未泄漏。覆盖普通远程 URL、本地 `asset`、`(unnamed)` 和文档占位符及 120 字符截断）
- `render_empty_and_none_session`
- `render_is_deterministic_and_omits_predicted_next`
- `render_truncation_is_unicode_char_safe`
- `render_unresolvable_tool_name_falls_back_to_tool`
- `render_thinking_fence_escapes_nested_backticks`

- [ ] **Step 3: 运行测试确认失败（RED）**

Run: `cargo test -p arbitrate-surfaces --locked --test sessionexport`
Expected: FAIL（`not yet implemented`）。

- [ ] **Step 4: 实现 `crates/arbitrate-surfaces/src/sessionexport.rs`**

关键实现细节：
- 折叠常量：`ARGS_MAX = 160`、`ARG_VALUE_MAX = 60`、`ARGS_KEYS_MAX = 3`、`RESULT_MAX = 200`、`ASSET_REF_MAX = 120`。
- **图片 `data:` URL 防泄漏占位符**：
  ```rust
  fn format_image_ref(img: &ImagePart) -> String {
      if !img.asset.is_empty() {
          return truncate(&img.asset, ASSET_REF_MAX);
      }
      if let Some(rest) = strip_ascii_prefix_ignore_case(img.url.trim_ascii_start(), "data:") {
          // 逗号后的内容是载荷。只检查头部第一段，且只输出通过语法校验的 MIME。
          let mime = rest
              .split_once(',')
              .map(|(header, _)| header.split(';').next().unwrap_or_default())
              .filter(|mime| valid_display_mime(mime));
          return match mime {
              Some(mime) => format!("(inline data: {mime})"),
              None => "(inline data)".to_string(),
          };
      }
      if !img.url.is_empty() {
          return truncate(&img.url, ASSET_REF_MAX);
      }
      "(unnamed)".to_string()
  }

  fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
      let (head, rest) = value.split_at_checked(prefix.len())?;
      head.eq_ignore_ascii_case(prefix).then_some(rest)
  }

  fn valid_display_mime(mime: &str) -> bool {
      fn valid_component(component: &str) -> bool {
          component
              .as_bytes()
              .first()
              .is_some_and(u8::is_ascii_alphanumeric)
              && component
                  .bytes()
                  .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
      }

      mime.len() <= 64
          && mime
              .split_once('/')
              .is_some_and(|(kind, subtype)| valid_component(kind) && valid_component(subtype))
  }
  ```
- **结构化工具参数渲染（紧凑确定性 JSON，登记为有意偏差）**：
  - 单行转义将实际 CR 和 LF 分别替换为可见的 `\r` 和 `\n`，保留已有反斜杠。先解析 `serde_json::Value`，解析失败、非对象或空对象时对 `raw.trim()` 做单行转义，再按 `ARGS_MAX` 截断。空串不渲染参数段。
  - 对非空对象先按原始解码键排序取前 3 个，然后转义显示用的键。`Value::String(s)` 直接转义解码值，保留无外引号的格式。其余值用 `v.to_string()` 生成紧凑 JSON，其中的换行已由 JSON 序列化处理。
  - 处理后的每值按 `ARG_VALUE_MAX` 截断，再拼接 `k=v`，超出 3 键时追加 ` …(+N more)`，最后将完整参数摘要按 `ARGS_MAX` 截断。
- `write_fence(out, info, content)`：从 `"```"` 起循环 `while content.contains(&fence) { fence.push('`'); }`。
- `truncate(s, max_chars)`：按 Unicode 标量值（`chars()`）计数，超限时保留前 `max_chars - 1` 个字符并追加 `…`。

- [ ] **Step 5: 运行格式、Clippy、依赖图与测试验证（GREEN）**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-surfaces --all-targets --locked -- -D warnings
cargo test -p arbitrate-surfaces --locked -- -q
cargo test --locked --test dependency_graph -- -q
```

Expected: 全部测试通过，零格式与 Clippy 警告，`dependency_graph` 全绿。

- [ ] **Step 6: 提交 Task 5**

```sh
git add Cargo.lock crates/arbitrate-surfaces/Cargo.toml crates/arbitrate-surfaces/src/lib.rs crates/arbitrate-surfaces/src/sessionexport.rs crates/arbitrate-surfaces/tests/sessionexport.rs
git commit -m "feat(surfaces): 实现确定性 sessionexport Markdown 渲染"
```

---

### Task 6: 全量验收门禁、三平台原生 CI 与归档签收

**Files:**
- Commit (before/with acceptance): `docs/superpowers/plans/2026-12-03-m2-plan2-session-assets.md`
- Modify (after 3-platform CI green): `docs/MIGRATION.md`（仅更新 §3 Plan 2 行状态为 `CI 已通过（待合并，实现 SHA <sha>）`）
- Modify (same implementation PR): `docs/m2-state-schema.md` §1.2 / §2.5 / §2.6、`docs/DECISIONS.md` D08、`docs/plans/m2-headless-agent.md` §M2.1 与 §3 的相关行（仅同步本计划变更的契约）
- Create (after 3-platform CI green): `docs/archive/m2-plan2-session-assets/README.md`（写明冻结实现 SHA、三平台 CI 实际结果，并相对链接本计划原件与 §行为覆盖记录，不复制计划正文快照）

- [ ] **Step 1: 运行完整本地门禁**

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-state -p arbitrate-surfaces --all-targets --locked -- -D warnings
cargo test -p arbitrate-state -p arbitrate-surfaces --locked -- -q
cargo test --locked --test dependency_graph -- -q
cargo test --workspace --locked -- -q
```

Expected: 全部通过，0 失败，0 警告；核对冻结资产 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 未被改动；逐条核对 §行为覆盖记录 全部用例真实存在并通过。

- [ ] **Step 2: 提交计划原件并推送功能分支触发三平台原生 CI**

```sh
git add docs/superpowers/plans/2026-12-03-m2-plan2-session-assets.md
git commit -m "docs(plan): 记录 M2.1 Plan 2 执行计划与行为覆盖表"
git push -u origin feat/m2-plan2-session-assets
```

记录冻结实现提交 SHA（含全部代码、测试与计划原件的提交 SHA），等待 Linux / macOS / Windows 三个原生 CI job 全部绿色完成：
```sh
gh run list --repo bluetoblack9/JueHArbitrate --branch feat/m2-plan2-session-assets --limit 5 --json databaseId,headSha,status,conclusion,workflowName
gh run view <run_id> --repo bluetoblack9/JueHArbitrate --json jobs --jq '.jobs[] | {name, status, conclusion}'
```

- [ ] **Step 3: 三平台 CI 全绿后、发 PR 前回写验收状态与权威契约**

1. 在 `docs/MIGRATION.md` §3 将 **Plan 2** 行状态更新为 `CI 已通过（待合并，实现 SHA <short-sha>）`（不提前将 §1 M2.1 汇总标为已签收，待 Plan 2 与 Plan 3 均合入后再由收口更新）。
2. 创建 `docs/archive/m2-plan2-session-assets/README.md`，记录：
   - 冻结实现 SHA 与对应的 GitHub Actions Run ID；
   - Linux（含 `cargo-deny` 与 `x86_64-unknown-linux-musl` check）、macOS、Windows 三个原生 job 的实测结果。单独登记 Windows 资产链接测试是否实际创建了链接，注明系统权限受限时通过的打开选项与元数据单测；
   - 本地验证平台与结果；
   - 指向 [计划原件与行为覆盖记录](../../superpowers/plans/2026-12-03-m2-plan2-session-assets.md) 的相对链接（不重复复制计划快照）。
3. 按 [MIGRATION §5](../../MIGRATION.md) 在同一实现 PR 回写以下契约。
   - `docs/m2-state-schema.md` §1.2 补充超出 `0000..=9999` 年范围时显示 `Unix seconds: <secs>`，持久化仍是 `i64`。§2.5 补充托管与独立 transcript 的写入入口、保留文件名与锁规则，以及分叉先提交再追加。§2.6 补充先按合法首行选定最近会话，再按入口读取或恢复。
   - `docs/DECISIONS.md` D08 记录独立 transcript 采用 `<filename>.lock`，以及只允许绑定到托管会话的 `SessionWriter` 改写其 JSONL。
   - `docs/plans/m2-headless-agent.md` §M2.1 的模块表和 §3 的接口表同步 `assets`、`session`、`sessionexport` 三行。分别记录托管资产条目拒绝跟随链接、`save_atomic` 与独立 `save_to` 的入口分工，以及工具参数摘要单行转义和时间输出回退规则。
4. 提交并推送，随后在 GitHub 创建目标 `main` 的 PR（待 PR CI 与评审通过后使用 merge commit 合并）。

```sh
git add docs/MIGRATION.md docs/m2-state-schema.md docs/DECISIONS.md docs/plans/m2-headless-agent.md docs/archive/m2-plan2-session-assets/README.md
git commit -m "docs(archive): 登记 M2.1 Plan 2 三平台 CI 验收与归档索引"
git push
```
