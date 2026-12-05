# M2.1（下）记忆/灵魂、双层检查点与技能系统执行计划（M2 Plan 3）

> **状态**：r5（2026-12-04）补齐归档恢复预检、File CAS 重启屏障与审计校验、严格读取验收，待实施。
> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `arbitrate-state` 中完整交付 M2.1（下）的持久化领域模块——`memory`（项目记忆与衰减 GC）、`soul`（用户画像读写/保留自定义段落/合并维护/token 截断）、`checkpoint`（Git 轮次快照 + File CAS 细粒度 undo/redo）、`skill`（解析/三层加载/Manifest）、`skillstats`（并发追加与容错聚合）与 `skillmgr`（私有暂存 `stage_id` + `local`/`git`/`https` 归档解包 + `create`/`update`/`write_project`/`DraftStore`），覆盖 [docs/m2-test-matrix.md](../../m2-test-matrix.md) `#3`/`#4`/`#6`（Plan 3 域）/`#8`，经三平台原生 CI 验证后签收。

**Architecture:** Plan 3 在 `feat/m2plan3` 工作树推进，起草基线为 `main@71b15cb`。该基线上 `fs_atomic` 自包含，涵盖原子写、时间、熵源与清理原语。若实施基线已纳入 Plan 2 的 `atomic.rs`，合入时才复用等价原语，Task 1 的平台和错误契约仍适用。`tests/corruption_state.rs` 承接 Plan 3 状态域。各模块归 `arbitrate-state`，通过 M2.0 的 `TarballFetcher`、`GitFetcher`、`ChangeKind`、`ActionSummary` 与上层解耦。

**Tech Stack:** Rust `1.90.0`（`rust-toolchain.toml`）· edition `2024` · `arbitrate-core`（`paths` / `frontmatter`）· `serde` / `serde_json`（禁 `preserve_order`）· `sha2` · `flate2`（`rust_backend`）· `tar` · `zip`（纯 Rust `deflate`）· `std::fs::File::lock`（Rust 1.89+ 稳定）· 纯 `std` UTC 日历算术。**不新增或修改 `Cargo.toml` / `Cargo.lock` 依赖。**

## Global Constraints

- **工具链与锁定构建**：固定 Rust `1.90.0`（edition `2024`），格式门禁为 `cargo fmt --check --all`。构建、检查、Clippy 和测试均使用 `--locked`，第三方依赖维持现有锁定版本。
- **纯层隔离与单静态二进制（D02 / D05）**：`arbitrate-state` 仅依赖 `arbitrate-core`，外部传递闭包严禁引入 `reqwest`/`hyper`/`h2`/`rustls`/`tokio`/`ratatui`/`crossterm`/`landlock` 及任何 C 压缩库（`libz-sys`/`bzip2-sys`/`zstd-sys`）；`tests/dependency_graph.rs` 默认与 `--all-features` 双门禁必须持续全绿。
- **每任务验证顺序**：先写 Rust 行为测试，确认命令确实运行目标用例且因对应行为缺失而失败，再实现并运行同一用例和任务测试。新增模块只搭建供红灯编译的最小接口骨架。每次任务提交前依次执行 `cargo fmt --all`、`cargo fmt --check --all` 和任务测试。全量 Clippy 与本批测试目标的 Clippy 统一在 Task 6 实现提交前执行。
- **前缀缓存键序不变量（D03）**：workspace 禁开 `serde_json/preserve_order`；`memory::ProjectMemory::index()` 按 `name` 字典序稳定输出，`skill::SkillSet::manifest()` 按确定发现序单行输出且永不含 `body`。
- **Rust 原生 Schema v1 与零 Go 历史兼容（D01 / D09）**：
  - 数据根 `~/.arbitrate`（`$SEEK_HOME` 覆盖）、项目目录 `<canonical_cwd>/.arbitrate`，无 `~/.seek`/`.seek` 回退；保留 `SEEK_*` 环境变量名（`SEEK_HOME`、`SEEK_MEMORY_HALFLIFE_DAYS`、`SEEK_AUTO_DREAM`、`SEEK_AUTO_DREAM_SESSIONS`、`SEEK_AUTO_DREAM_DAYS`）。
  - 所有持久化时间统一 Unix epoch 秒（`i64`，UTC）。
  - **强一致域默认 hard error**：`manifest.json`、`memory.jsonl`（单行上限 `4 MiB`）、`archived.jsonl`（单行上限 `4 MiB`）、`observe-stats.json`、`dream-state.json`、`soul.md` frontmatter、`checkpoints.jsonl`（单行上限 `4 MiB`）、`checkpoints/index.jsonl`（单行上限 `4 MiB`）、`.install.json` 遇到缺失/非 `1` `schema_version` 或损坏 JSON 一律明确报错，禁止静默跳过或置空。
  - **遥测特例 `.stats.jsonl`（§1.5 / §5.2）**：单行损坏 JSON、缺失或非 `1` 的 `schema_version`、缺失或空字符串 `skill` 均跳过、计入 `corrupt_lines` 并发出告警，不阻断其余统计读取。
  - **草稿旁路特例 `.distill.json`（§5.3）**：`DraftStore::{list_all_drafts, list_drafts, read_draft}` 遇到缺失、损坏或未知 `schema_version` 降级为 `status = "(no sidecar)"` / `suggested_scope = "project"`（确保坏草稿仍可见且可删除）；`DraftStore::strengthen_draft` 严格报错。
- **权限与原子写（§1.3）**：
  - 仅用户数据根下的私密持久化目录与文件（`private_mode == true`）在 Unix 设置 `0700` 目录（仅对新建与目标目录生效，不 `chmod` 既有祖先目录如 `/tmp`/`$HOME`）与 `0600` 文件；写入共享项目树文件（`<cwd>/.arbitrate/project-id`、`<cwd>/.arbitrate/skills/...`、`checkpoint` 恢复的工作区文件、`skillmgr::create` 的 `project`/`into` 目录）时 `private_mode == false`，绝不篡改用户项目目录权限为 `0700`。
  - 原子写采用同目录排他 `.tmp`（`create_new(true)`）→ `write_all` → `sync_all` → 关闭句柄 → `rename_with_retry`（仅 `#[cfg(windows)]` 对共享/锁冲突 `PermissionDenied` 或 `raw_os_error == Some(32 | 33)` 有界重试）；使用 RAII `TempFileGuard` 确保 `write_all`/`sync_all`/`rename` **任一阶段失败均清理 `.tmp`**。
- **与 M2.0 已固化契约完全兼容**：保留 `arbitrate_state::checkpoint::{ChangeKind, ActionSummary}` 与 `arbitrate_state::skillmgr::{FetchError, TarballFetcher, GitFetchRequest, GitFetchResult, GitFetcher}` 原有签名与 serde 语义，确保 `crates/arbitrate-state/tests/contracts.rs` 零修改通过。
- **权威 Schema 同步回写（AGENTS.md）**：Task 1 在同 PR 内同步更新 `docs/m2-state-schema.md`：
  - 新增 **§3.5 `dream-state.json`**，在 §1.5 强一致清单一并登记 Dream 和本批恢复意图文件。
  - 在 **§3.2** 登记 Task 2 的写入侧行长校验、有待恢复归档时的读写行为及事务文件。
  - 补齐 **§4** 的 Git 记录、File CAS 字段和恢复语义，以 Task 4 的快照、回放及待恢复操作描述为准。
  - 在 **§5.1** 登记来源包的保留安装记录、同目标变更锁与发布失败的恢复约定，以 Task 6 为准。
  - 修正 **§5.2 `.stats.jsonl`** 中 `session_id`/`project_id`/`stage`/`verdict` 为 `默认 ""，空串省略`（保留 `schema_version`、`ts` 必填，`skill` 必填且非空）；
  - 新增 **§5.3 `.distill.json`（草稿旁路元数据）**。
- **冻结资产零触碰（D18）**：严禁修改 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 与 `assets/builtin-skills/*.md`；`skill` 通过 `include_bytes!` 直接嵌入已适配的 4 个内建技能文件。

---

## 文件改动总览

| 任务 | 新建 / 修改路径 | 职责边界 |
|---|---|---|
| Task 1 | Create: `crates/arbitrate-state/src/fs_atomic.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs`, `docs/m2-state-schema.md` (§1.5/§3.2/§3.5/§4/§5.1–§5.3) | 内部原子写原语（RAII `.tmp` 清理、`private_mode` 隔离、Windows-only 共享冲突重试、`remove_dir_all_force` 清理只读 `.git`）、严格内存有界 4 MiB 行读（`fill_buf`/`consume`）、SHA-256、128-bit OS CSPRNG 令牌、纯 `std` UTC 历法（欧几里得除法兼容负 epoch）；同步更新 `m2-state-schema.md` |
| Task 2 | Create: `crates/arbitrate-state/src/memory.rs`, `crates/arbitrate-state/src/memory/{types,project,score,cadence}.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs` | M 层项目记忆存储、`manifest.json` / `memory.jsonl` / `archived.jsonl` / `observe-stats.json` / `dream-state.json`、`.arbitrate/project-id` 与目录移动、`load_read_only` 零写盘、衰减 GC / 宽限期 / 归档 / 自动晋升、`DreamState` 节奏 |
| Task 3 | Create: `crates/arbitrate-state/src/soul.rs`, `crates/arbitrate-state/src/soul/{tokens,merge,maintenance}.rs`, `crates/arbitrate-state/tests/memory_soul.rs`, `crates/arbitrate-state/tests/project_identity.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs` | `soul.md` frontmatter 校验与共享围栏感知章节解析、`set_sections` 保留用户自定义段落、`estimate_tokens`、~500 token 按 bullet 截断、`LCandidate` 双向 Markdown、`merge_into_l`（Jaccard/Levenshtein）、Pending 晋升/淘汰维护；场景 `#3` 与 `#8` 集成验收 |
| Task 4 | Modify: `crates/arbitrate-state/src/checkpoint.rs`<br>Create: `crates/arbitrate-state/src/checkpoint/{git,file}.rs`, `crates/arbitrate-state/tests/checkpoint.rs` | 双层安全网：`GitRunner` 抽象 + 每轮至多一次 Git stash ref 快照（支持 `-resume` 续接 `turn_idx`、fail-closed `git status`、`list`/`restore`/`prune`）+ File CAS 两阶段快照（`ZeroSHA="0"`、分片 blob、1 KiB NUL 二进制检测含新建二进制文件、跳过 `.arbitrate/`、部分结果 `UndoOutcome`/`RedoOutcome`、外部修改检测与跨进程 redo 截断回放、`keep_on_exit`）；场景 `#4` 集成验收 |
| Task 5 | Create: `crates/arbitrate-state/src/skill.rs`, `crates/arbitrate-state/src/skillstats.rs`<br>Modify: `crates/arbitrate-state/src/lib.rs` | `SKILL.md` 解析（复用 `core::frontmatter`）、嵌入 4 个 builtin、三层遮蔽加载（`read_dir` 精确区分大小写 FS）、`.install.json`（§5.1）、`SkillSet::manifest()`；`.stats.jsonl` 旁路 `.stats.jsonl.lock`（`read+write` 模式兼容 Windows `LockFileEx`）并发追加、坏行/未知版本容错计数与告警（§5.2 特例）、调用/漏斗/空闲聚合 |
| Task 6 | Modify: `crates/arbitrate-state/src/skillmgr.rs`<br>Create: `crates/arbitrate-state/src/skillmgr/{stage,archive,manage,create,draft}.rs`, `crates/arbitrate-state/tests/skill_and_mgr.rs`, `crates/arbitrate-state/tests/corruption_state.rs`<br>Acceptance: `docs/MIGRATION.md`, `docs/archive/m2-plan3-memory-checkpoint-skill/README.md` | 私有 `StageStore`（独立 `git-checkout`、安全拷贝、`stage_id` 与内容摘要、同目标锁、发布失败回滚与恢复）、`local`/`git`/`https`（tar.gz/tar/zip 兼容 `./` 且防 zip-slip/ADS/保留设备名/symlink/条目数/体积炸弹 + sha256 + 兄弟目录停泊剥离）、`install`/`uninstall`/`update`/`update_all`/`create`/`write_project_skill`、`DraftStore`；场景 `#6`（Plan 3 域）损坏输入验收、全量本地与三平台 CI 门禁及归档 |

---

### Task 1: 内部原子写与纯 `std` 时间/哈希底座（`fs_atomic`）及 Schema 同步更新

**Files:**
- Create: `crates/arbitrate-state/src/fs_atomic.rs`
- Modify: `crates/arbitrate-state/src/lib.rs`
- Modify: `docs/m2-state-schema.md`（§1.5、§3.2、§3.5、§4、§5.1–§5.3）

**Interfaces:**
- Consumes: `std::{fs, io, path, sync, time}`, `sha2::{Digest, Sha256}`
- Produces (`pub(crate)` in `arbitrate_state::fs_atomic`):
  - `pub(crate) enum BoundedReadError { Io(io::Error), LineTooLong { line_no: usize, limit: usize }, InvalidUtf8 { line_no: usize } }`
  - `pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()>`（Unix 上以 `DirBuilder::new().recursive(true).mode(0o700)` 创建目录，仅对最终 `dir` 调用 `set_permissions(0o700)`，绝不篡改既有祖先目录如 `/tmp`/`$HOME`）
  - `pub(crate) fn set_private_file_mode(path: &Path) -> io::Result<()>`（Unix `0o600`，非 Unix no-op）
  - `pub(crate) fn atomic_write_workspace_file(path: &Path, data: &[u8], mode: Option<u32>) -> io::Result<()>`（复用原子写核心和普通目录创建模式。Unix 有指定 mode 时在替换前将权限应用到临时文件，Windows 忽略 mode）
  - `pub(crate) fn atomic_write_bytes(path: &Path, data: &[u8], private_mode: bool) -> io::Result<()>`
  - `pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()>`（`#[cfg(windows)]` 对 `PermissionDenied` / `raw_os_error == Some(32 | 33)` 退避重试最多 6 次；非 Windows 单次 `fs::rename`）
  - `pub(crate) fn remove_dir_all_force(path: &Path) -> io::Result<()>`（`#[cfg(windows)]` 先经 `symlink_metadata` 递归清除只读属性，不跟随符号链接，解决 `.git/objects/*` 只读删除失败；非 Windows 直接 `fs::remove_dir_all`，`NotFound` 视为 `Ok(())`）
  - `pub(crate) fn remove_entry_force(path: &Path) -> io::Result<()>`（使用 `symlink_metadata` 分派目录、普通文件及链接。目录走 `remove_dir_all_force`，链接只移除目录项，Windows 目录链接用 `remove_dir`。Windows 仅在删除普通只读文件前清除只读位，`NotFound` 幂等成功）
  - `pub(crate) fn read_lines_bounded(path: &Path, max_line_bytes: usize) -> Result<Vec<String>, BoundedReadError>`
  - `pub(crate) fn sha256_hex(data: &[u8]) -> String`
  - `pub(crate) fn opaque_hex_token_32() -> io::Result<String>`
  - `pub(crate) fn unix_now_secs() -> i64`
  - `pub(crate) fn format_ymd_utc(epoch_secs: i64) -> String`
  - `pub(crate) fn parse_ymd_utc(s: &str) -> Option<i64>`
  - `pub(crate) fn format_rfc3339_utc(epoch_secs: i64) -> String`

- [ ] **Step 1: 同步更新 `docs/m2-state-schema.md`（§1.5、§3.2、§3.5、§4、§5.1–§5.3）**

按 Global Constraints 更新权威 Schema。将 Task 2 的 `ArchiveIntent` 转录到 §3.2，Task 4 的 `GitCheckpointIntent` 与 `FileRestoreIntent` 转录到 §4，Task 6 的 `InstallIntent` 转录到 §5.1。每种意图保留所列名称、类型和约束，版本固定为 `1`。所有字段写出且读取时必需（包括允许 `null` 的字段），拒绝缺失、重复、额外字段、类型错或语义不一致。

四种意图及嵌套的 `RestoreFileState` 均使用 `#[serde(deny_unknown_fields)]`，从原始 JSON 字节直接反序列化到对应类型，以保留重复键检测。所有必需但可为 `null` 的字段使用 `#[serde(deserialize_with = "serde::Deserialize::deserialize")]` 且不声明 `default`。已有 `GitCheckpoint` 和 `FileEvent` 沿用各自 Schema 的字段与约束。

Task 2、4、6 的 Rust 验收通过各自实际恢复入口读取磁盘 fixture，验证四种意图的读写往返。四种意图及嵌套的 `RestoreFileState` 都覆盖缺键、重复键、额外字段、错误类型和业务约束不符。每个必需可空字段分别验证省略失败和合法显式 `null` 成功，成功用例还检查序列化会写出该键。重复键 fixture 直接写原始 JSON 字节，禁止先解析为 `serde_json::Value` 或通过 map/对象构造。失败用例检查恢复入口的错误及现场保留。其余章节按下列契约更新。

1. **§3.5 `dream-state.json`**（`<root>/dream-state.json`，并补列于 §1.5 强一致清单）：
   - `schema_version: u32`（必填，恒为 `1`，未知值 hard error）
   - `last_dream_at: Option<i64>`（默认 `None`，空时省略）
   - `sessions_since_dream: u64`（默认 `0`）
2. **§4 `checkpoints.jsonl` 与 `checkpoints/index.jsonl`**：
   - `checkpoints.jsonl` 新增 2 项可选展示字段（`#[serde(default, skip_serializing_if = "String::is_empty")]`）：`head_before: String`、`branch: String`。
   - `checkpoints/index.jsonl` 记录 `kind`、`undo_of`、`tool`、`tool_call_id`、取消标记和 Unix 模式，精确类型与默认值见 Task 4 的 `FileEvent`。`before_sha` 和 `after_sha` 保持必填，仅未完成的原始捕获行（含已取消的捕获）允许显式空 `after_sha`。恢复审计行通过 `undo_of` 关联既有事件。写入边界、分支废弃与待恢复操作按 Task 4 落盘。
3. **§5.2 `.stats.jsonl`**：
   - 将 `session_id`、`project_id`、`stage`、`verdict` 统一标为 `默认 ""，空串省略`（与常规技能调用行和上游省略空字段行为严格一致；保留 `schema_version`、`ts` 必填，`skill` 必填且非空）。
4. **§5.3 `.distill.json`（草稿箱旁路元数据，位于 `<root>/skills/.drafts/<name>/.distill.json`）**：
   - 记录 `schema_version: u32 (= 1)`、`created_at: i64`、`updated_at: i64`、`status`、`recurrence`、`suggested_scope`、`sources`、`evidence`、`filter_trace`、`generator`；明确其容错边界：`list_*`/`read_draft` 遇到缺失、损坏或非 `1` 版本降级为 `"(no sidecar)"` / `"project"`（保障坏草稿仍可见可删），`strengthen_draft` 严格报错。

- [ ] **Step 2: 先写并运行原子写失败测试**

在 `fs_atomic.rs` 搭建最小测试入口，用模块私有、仅 `#[cfg(test)]` 可见的 rename 故障注入验证既有文件字节保持不变、错误得以回传、同目录没有遗漏的 `.tmp`。运行 `cargo test -p arbitrate-state --locked --lib fs_atomic::tests::atomic_write_rename_failure_preserves_original`，确认该测试运行一次并因失败处理尚未实现而 FAIL。

- [ ] **Step 3: 实现 `fs_atomic.rs`，在 `lib.rs` 声明 `pub(crate) mod fs_atomic;` 并运行任务单测**

核心实现要求：
1. **`atomic_write_bytes(path, data, private_mode)`**：
   - `private_mode == true` 时调用 `ensure_private_dir(parent)`；`private_mode == false` 时复用 `atomic_write_workspace_file(path, data, None)`，由它调用普通 `fs::create_dir_all(parent)`，保持既有项目目录权限。
   - 同目录排他临时文件 `<file_name>.<pid>.<counter>.tmp`（`OpenOptions::new().write(true).create_new(true)`，Unix 模式 `0o600` / `0o644`），挂 RAII `TempFileGuard`（`Drop` 自动删除未提交的 `.tmp`）。工作区原子写将准备临时文件和替换目标拆为两个内部步骤，`atomic_write_workspace_file` 连续执行这两步。Task 4 复用这两步，在准备时读取临时文件的实际权限，持久化恢复意图后再发布同一临时文件。
   - `write_all(data)` → `sync_all()` → 显式 `drop(file)` 关闭句柄 → `rename_with_retry(&tmp, path)` → 解除 `TempFileGuard`。
2. **`read_lines_bounded(path, max_line_bytes)`**：
   - 使用 `BufReader` 的 `fill_buf()` / `consume()` 逐块读取，单行内存严格上限 `max_line_bytes + 2` 字节；剥离末尾 `\n` 及可选 `\r` 后校验 `line.len() <= max_line_bytes`，超限立即返回 `LineTooLong`（杜绝大文件无换行 OOM）。
3. **`opaque_hex_token_32() -> io::Result<String>`**：读取 16 字节系统熵并编码为 32 位小写 hex。Unix 用 `File::open("/dev/urandom")?.read_exact(&mut bytes)`；Windows 用 `#[cfg(windows)]`、`#[link(name = "bcrypt")]` 的私有 `unsafe extern "system"` 绑定 `BCryptGenRandom(*mut c_void, *mut u8, u32, u32) -> i32`，传空算法句柄、16 字节可写缓冲区、长度 `16` 和 `BCRYPT_USE_SYSTEM_PREFERRED_RNG = 0x2`。仅 `NTSTATUS == 0` 返回令牌，其余用 `io::Error::other` 保留状态码。把 unsafe 限在该调用并说明指针、长度和句柄约束，保留 Cargo 依赖。Windows 原生 CI 必须覆盖链接和实际令牌生成。[Microsoft CNG API](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptgenrandom)
4. **纯 `std` UTC 历法**：使用 `epoch_secs.div_euclid(86_400)` / `rem_euclid(86_400)` 兼容负 epoch + Howard Hinnant 历法公式；`parse_ymd_utc` 反向断言 `format_ymd_utc(ts) == s` 拒绝非法日期。
5. **单元测试**：覆盖原子写零 `.tmp` 残留、`private_mode` 权限隔离（不改祖先目录与项目目录权限）、`remove_dir_all_force` 删除含只读文件的目录树、`read_lines_bounded` 边界与大行早停、`sha256_hex("hello")`、`opaque_hex_token_32` 的长度、字符集及多次生成、UTC 历法含负 epoch 与闰年/非法日期校验。

Run: `cargo test -p arbitrate-state --locked --lib fs_atomic -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 1**

```sh
git add docs/m2-state-schema.md crates/arbitrate-state/src/fs_atomic.rs crates/arbitrate-state/src/lib.rs
git commit -m "feat(state): 新增内部原子写与纯std时间辅助并同步m2-state-schema细节"
```

---

### Task 2: 项目记忆存储、衰减 GC 与 Dream 节奏（`arbitrate-state::memory`）

**Files:**
- Create: `crates/arbitrate-state/src/memory.rs`
- Create: `crates/arbitrate-state/src/memory/types.rs`
- Create: `crates/arbitrate-state/src/memory/project.rs`
- Create: `crates/arbitrate-state/src/memory/score.rs`
- Create: `crates/arbitrate-state/src/memory/cadence.rs`
- Modify: `crates/arbitrate-state/src/lib.rs`

**Interfaces:**
- Consumes: `arbitrate_core::paths::{Paths, ROOT_DIR_NAME, project_id}`, `crate::fs_atomic::*`
- Produces (`pub mod memory` 完整公开契约):
  ```rust
  pub const SCHEMA_VERSION: u32 = 1;
  pub const MAX_JSONL_LINE_BYTES: usize = 4 * 1024 * 1024;
  pub const DEFAULT_HALF_LIFE_SECS: i64 = 30 * 86_400;
  pub const STALENESS_THRESHOLD: f64 = 0.5;
  pub const ARCHIVE_THRESHOLD: f64 = 0.1;
  pub const ARCHIVE_STALE_PERSISTENCE_SECS: i64 = 60 * 86_400;
  pub const GRACE_PERIOD_SECS: i64 = 7 * 86_400;
  pub const AUTO_SOURCED_GRACE_PERIOD_SECS: i64 = 30 * 86_400;
  pub const AUTO_PROMOTE_OBSERVATIONS: u64 = 3;
  pub const AUTO_PROMOTE_RECALLS: u64 = 3;
  pub const DEFAULT_DREAM_EVERY_SESSIONS: u64 = 20;
  pub const DEFAULT_DREAM_EVERY_DAYS: u64 = 14;
  pub const MAX_M_INDEX_TOKENS: usize = 1500;
  pub const ENV_HALF_LIFE_DAYS: &str = "SEEK_MEMORY_HALFLIFE_DAYS";
  pub const ENV_AUTO_DREAM: &str = "SEEK_AUTO_DREAM";
  pub const ENV_AUTO_DREAM_SESSIONS: &str = "SEEK_AUTO_DREAM_SESSIONS";
  pub const ENV_AUTO_DREAM_DAYS: &str = "SEEK_AUTO_DREAM_DAYS";
  pub const GC_ARCHIVE_REASON: &str = "decay-gc";

  #[derive(Debug)]
  pub enum MemoryError {
      NotFound(String),
      EmptyName,
      InvalidSchemaVersion { path: PathBuf, line: Option<usize>, found: u32 },
      MissingSchemaVersion { path: PathBuf, line: Option<usize> },
      CorruptJson { path: PathBuf, line: Option<usize>, detail: String },
      EmptyEntryName { path: PathBuf, line: usize },
      RecoveryRequired { path: PathBuf },
      LineTooLong { path: PathBuf, line: usize, limit: usize },
      Io { path: PathBuf, source: io::Error },
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct Manifest {
      pub schema_version: u32,
      pub project_id: String,
      pub abs_path: String,
      pub created_at: i64,
      pub updated_at: i64,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct Entry {
      pub schema_version: u32,
      pub name: String,
      pub tagline: String,
      pub content: String,
      #[serde(default, skip_serializing_if = "Vec::is_empty")]
      pub tags: Vec<String>,
      #[serde(default)] pub pinned: bool,
      #[serde(default)] pub auto_sourced: bool,
      #[serde(default)] pub observe_count: u64,
      #[serde(default)] pub recall_count: u64,
      pub created_at: i64,
      pub updated_at: i64,
      #[serde(default)] pub last_recalled_at: i64,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      pub stale_since: Option<i64>,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      pub archived_at: Option<i64>,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      pub archive_reason: Option<String>,
  }
  // Entry::new(name, tagline, content) -> Self; Entry::is_stale(&self) -> bool

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct IndexEntry { pub name: String, pub tagline: String }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct ObserveStats {
      pub schema_version: u32,
      #[serde(default)] pub sessions_observed: u64,
      #[serde(default)] pub candidates_seen: u64,
      #[serde(default)] pub candidates_saved: u64,
      pub updated_at: i64,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct GcReport {
      pub examined: usize,
      pub skipped: usize,
      pub marked_stale: usize,
      pub unmarked_stale: usize,
      pub archived: usize,
      pub half_life_secs: i64,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct DreamState {
      pub schema_version: u32,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      pub last_dream_at: Option<i64>,
      #[serde(default)] pub sessions_since_dream: u64,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct DueResult {
      pub due: bool,
      pub sessions_trigger: bool,
      pub days_trigger: bool,
      pub session_cap: u64,
      pub day_cap: u64,
      pub sessions_seen: u64,
      pub since_last_dream_secs: i64,
  }

  // ProjectMemory 内部持 `RwLock<ProjectState>`，满足 `&self` 并发安全与 `Send + Sync`
  pub fn is_valid_project_id(s: &str) -> bool;
  pub fn parse_project_id_marker(bytes: &[u8]) -> Option<String>; // 精确 17 字节: 16 lowercase hex + '\n'
  pub fn resolve_memory_project_id(canonical_cwd: &Path) -> String;
  pub fn score(entry: &Entry, now: i64, half_life_secs: i64) -> f64;
  pub fn half_life_from_str(val: Option<&str>) -> i64;
  pub fn half_life_from_env() -> i64;
  pub fn auto_dream_enabled_from(val: Option<&str>) -> bool;
  pub fn auto_dream_enabled() -> bool;

  impl DreamState {
      pub fn path(paths: &Paths) -> PathBuf;
      pub fn load(paths: &Paths) -> Result<Self, MemoryError>;
      pub fn save(&self, paths: &Paths) -> Result<(), MemoryError>;
      pub fn is_due(&self, now: i64) -> DueResult;
      pub fn is_due_with_caps(&self, now: i64, session_cap: u64, day_cap: u64) -> DueResult;
  }

  impl ProjectMemory {
      pub fn load_or_create(paths: &Paths, canonical_cwd: &Path, now: i64) -> Result<Self, MemoryError>;
      pub fn load_read_only(paths: &Paths, canonical_cwd: &Path) -> Result<Option<Self>, MemoryError>;
      pub fn list_projects(paths: &Paths) -> Result<Vec<Self>, MemoryError>;
      pub fn id(&self) -> &str;
      pub fn memory_dir(&self) -> &Path;
      pub fn abs_path(&self) -> String;
      pub fn manifest(&self) -> Manifest;
      pub fn save(&self) -> Result<(), MemoryError>;
      pub fn add(&self, entry: Entry, now: i64) -> Result<Entry, MemoryError>;
      pub fn get(&self, name: &str) -> Option<Entry>;
      pub fn remove(&self, name: &str) -> Result<bool, MemoryError>;
      pub fn archive(&self, name: &str, reason: Option<&str>, now: i64) -> Result<Entry, MemoryError>;
      pub fn amend(&self, name: &str, append_content: &str, now: i64) -> Result<Entry, MemoryError>;
      pub fn touch_recall(&self, name: &str, now: i64) -> Result<Entry, MemoryError>;
      pub fn index(&self) -> Vec<IndexEntry>;
      pub fn entries(&self) -> Vec<Entry>;
      pub fn load_archived(&self) -> Result<Vec<Entry>, MemoryError>;
      pub fn load_observe_stats(&self) -> Result<Option<ObserveStats>, MemoryError>;
      pub fn save_observe_stats(&self, stats: &ObserveStats) -> Result<(), MemoryError>;
      pub fn run_gc(&self, now: i64) -> Result<GcReport, MemoryError>;
      pub fn run_gc_with_half_life(&self, now: i64, half_life_secs: i64) -> Result<GcReport, MemoryError>;
  }
  ```
- Internal persistence（`memory/project.rs`，`<memory_dir>/.archive-txn.json`）：
  ```rust
  struct ArchiveIntent {
      schema_version: u32,
      active_old_sha: Option<String>,
      active_new_sha: String,
      history_old_sha: Option<String>,
      history_new_sha: String,
  }
  ```
  `active` 对应 `memory.jsonl`，`history` 对应 `archived.jsonl`。摘要是完整文件原始字节的 64 位小写 SHA-256 hex。旧文件缺失用 JSON `null`，新摘要必有值。

- [ ] **Step 1: 先写并运行记忆写入和恢复测试**

在 `memory/project.rs` 加入 `oversized_record_preserves_memory` 和 `archive_retries_once_after_active_publish_failure`。第一项用 JSON 转义后刚好超过 4 MiB 的条目分别调用 `add` 与 `amend`，断言两份记录文件的字节和当前内存快照保持原值。第二项注入归档文件发布后、活动文件发布前的失败。只读重开返回 `RecoveryRequired` 且零写盘，持久化重开完成归档，再次归档同一已移除条目返回 `NotFound`，重开读得恰好一条归档。同时注入意图落盘后首次替换失败，断言重开可以使用保留的两份待发布文件完成事务。运行 `cargo test -p arbitrate-state --locked --lib memory::project::tests::`，确认两项均实际运行并在对应行为断言处 FAIL。

先写并运行同一测试目标中的两组补充用例。第一组经 `load_or_create` 恢复一个历史侧可发布、活动侧为第三种状态或待发布摘要不符的事务，断言 `RecoveryRequired`，意图、两份目标与两份 `.next` 的存在性及字节均保持原值。第二组经同一入口验证 `ArchiveIntent` 的严格读取，分别省略 `active_old_sha`、`history_old_sha` 并断言拒绝，分别在对应旧文件缺失时使用显式 `null` 并断言恢复成功。原始 JSON 重复键、其他结构错误及语义错误用例按 Task 1 总规则覆盖，并检查失败时保留上述文件。

- [ ] **Step 2: 实现 `memory/{types,project,score,cadence}.rs` 与 `memory.rs`**

精确行为契约：
1. **目录与指针**：
   - `memory_dir = paths.projects().join(&memory_pid).join("memory")`。
   - `load_or_create`：按项目标记确定 `memory_dir`，标记缺失或无效时回退 `project_id(canonical_cwd)`。按私有模式确保 `memory_dir` 存在，再取得稳定的 `memory/.write.lock` 独占锁，再恢复意图、读取或创建 `manifest.json`、加载 `memory.jsonl` 并原子发布 manifest。首建时保留首个成功写者的 `created_at`，每次更新 `updated_at = now`，项目移动时更新 `abs_path`。项目标记按 `format!("{id}\n")` best-effort 写回，已匹配时跳过；只读项目目录的标记写入失败不阻断记忆加载。
   - `load_read_only`：**绝对零写盘**（不建目录、不更新 `manifest`、不修复 `.arbitrate/project-id`）；按只读锁协议确认无归档意图后，`<memory_dir>/manifest.json` 缺失返 `Ok(None)`，存在则严格校验 `manifest.json` 与 `memory.jsonl`。
   - `list_projects`：纯只读遍历 `paths.projects()`，跳过非目录、无效 16-hex 名、以及不含 `memory/manifest.json` 的目录（如仅含 `assets`/`checkpoints`），未决归档意图按只读协议优先返回；若 `memory/manifest.json` 存在但损坏或未知 `schema_version` 返回硬错误（D09）；按 `project_id` 升序返回。
2. **锁序与写入**：
   - 所有持久化修改先获取稳定文件锁，再按需取得内部 `RwLock<ProjectState>`，释放顺序相反。仅内存的读取可单独取 `RwLock`，持内部锁等待文件锁的路径禁止出现。写锁用读写、创建、无截断方式打开并调用 `File::lock()`，解锁后保留锁文件。
   - `save()` 也先取写锁、恢复未决归档并刷新磁盘状态，再在同一锁内完成全部 4 MiB 序列化行长校验，然后发布 manifest 和当前记录。已打开且过期的句柄以重新读取的磁盘记录为更新基线，避免把其他写者已提交或已归档的条目写回。
   - `add`：拒空 `name`；强制 `schema_version = 1`；`updated_at = now`；`entry.created_at == 0` 时继承已有同名 `created_at` 否则置 `now`；`entry.last_recalled_at == 0` 置 `entry.created_at`；同名且 `existing.auto_sourced && entry.auto_sourced` 时 `entry.observe_count = existing.observe_count + 1`；`auto_sourced && observe_count >= 3` 自动翻 `auto_sourced = false`；保留原 `order` 位置并原子写 `memory.jsonl`。
   - `amend`：拼接 `format!("{}\n\n---\n{}\n\n{}", e.content, format_rfc3339_utc(now), append_content)`，更新 `updated_at = now`、`last_recalled_at = now`（不改 `recall_count`）。
   - `touch_recall`：`recall_count += 1`、`last_recalled_at = now`；`auto_sourced && recall_count >= 3` 翻 `auto_sourced = false`。
   - **写入校验**：所有强一致 JSONL 写入先按实际 JSON 序列化结果的 UTF-8 字节数检查上限（不计行末 LF），包含归档追加的元数据和转义开销。拒绝超限时保持既有文件和内存状态。Checkpoint 写入也使用同一校验约定。
   - **归档状态更新**：显式归档和 GC 共用同一事务。锁内完成未决事务、重读两文件和计算新状态，归档行记录 `archived_at = Some(now)` 与非空的 `archive_reason`。写入并同步 `.archive-active.next`、`.archive-history.next` 后，原子写 `ArchiveIntent`。随后依次替换 `archived.jsonl`、`memory.jsonl`，再移除意图并更新内存。常规记忆修改也在同一锁内恢复、重读和提交。
   - **中断恢复**：持久化打开或写入在同一写锁内先校验意图，并预检活动、历史两侧的目标及各自需要的待发布文件。目标匹配新摘要时该侧已完成，目标匹配旧摘要（旧摘要为 `null` 时目标须缺失）且待发布文件匹配新摘要时该侧可发布。任一侧无法判定时返回 `RecoveryRequired`，保持意图、两份目标及两份 `.next` 的存在性与字节原样。两侧均通过预检后，按历史、活动顺序发布仍待发布的侧；全部确认后才清除意图。意图写入前失败可清理待发布文件。意图落盘后的发布失败保留意图及未发布文件，下一次按同一规则预检并继续。
   - **只读锁与首次创建竞态**：`load_read_only`、`list_projects` 和 `load_archived` 用 `OpenOptions::new().read(true).open(lock_path)` 打开已有锁，在包括 Windows 的平台调用 `File::lock_shared()`。共享锁内检查意图再读取。只有打开返回 `NotFound` 时走无锁分支，读取前和读取后均检查意图，且读取后再次尝试打开锁。锁已出现则丢弃采样结果并按共享锁路径重读。锁仍缺失但检测到意图时返回 `RecoveryRequired`，即使 manifest 也缺失。权限及其他 I/O 错误原样上报。只读入口零创建、零修复。[Rust File::lock_shared](https://doc.rust-lang.org/std/fs/struct.File.html#method.lock_shared)
3. **衰减公式与 GC**：
   - `score` 与 `run_gc_with_half_life` 均防御 `half_life_secs <= 0` → 自动回退 `DEFAULT_HALF_LIFE_SECS`（防止除零/`NaN`/`+inf`）。
   - `last_active = entry.last_recalled_at.max(entry.updated_at).max(entry.created_at)`；`age = (now - last_active).max(0)`；`score = (entry.recall_count + 1) as f64 * (-(age as f64) / (hl as f64)).exp()`。
   - 跳过条件：`entry.pinned` OR `(entry.auto_sourced && now - entry.created_at < 30d)` OR `(now - entry.created_at < 7d)`。
   - 无变化（`!dirty`）不重写 `memory.jsonl`。
4. **单元测试**：覆盖全部 CRUD、自动晋升、PRD 4 组衰减校准点、`half_life <= 0` 防御、宽限期/置顶/60d 归档/无变化不重写、`load_read_only`（存在与不存在双态零写盘）、只读 `cwd` 容忍、`list_projects` 跳过无 `memory/` 目录、`observe-stats.json`、`DreamState` 与环境阈值解析。用双写者覆盖首次初始化、过期句柄 `save()`、写锁与内部锁顺序；另用 Rust fixture 覆盖 Windows 只读锁打开、仅有意图而无锁及读取期间首次创建锁。

- [ ] **Step 3: 运行测试验证 PASS**

Run: `cargo test -p arbitrate-state --locked --lib memory -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 2**

```sh
git add crates/arbitrate-state/src/memory.rs crates/arbitrate-state/src/memory/ crates/arbitrate-state/src/lib.rs
git commit -m "feat(state): 实现项目记忆存储、衰减GC、归档与Dream节奏"
```

---

### Task 3: `soul.md` 用户画像与合并维护 + 场景 `#3`/`#8` 集成测试

**Files:**
- Create: `crates/arbitrate-state/src/soul.rs`
- Create: `crates/arbitrate-state/src/soul/tokens.rs`
- Create: `crates/arbitrate-state/src/soul/merge.rs`
- Create: `crates/arbitrate-state/src/soul/maintenance.rs`
- Create: `crates/arbitrate-state/tests/memory_soul.rs`（覆盖矩阵 `#3`）
- Create: `crates/arbitrate-state/tests/project_identity.rs`（覆盖矩阵 `#8`）
- Modify: `crates/arbitrate-state/src/lib.rs`

**Interfaces:**
- Consumes: `arbitrate_core::paths::{Paths, canonical_project_root, normalize_canonical_path, project_id}`, `arbitrate_core::frontmatter`, `crate::fs_atomic::*`, `crate::memory::*`
- Produces (`pub mod soul` 完整公开契约):
  ```rust
  pub const SCHEMA_VERSION: u32 = 1;
  pub const MAX_SOUL_TOKENS: usize = 450;
  pub const TRUNC_NOTICE_BUDGET: usize = 15;
  pub const MAX_PENDING_TOKENS: usize = 2000;
  pub const MERGE_SIMILARITY_THRESHOLD: f64 = 0.55;
  pub const PROMOTE_SOURCE_THRESHOLD: usize = 3;
  pub const PROMOTE_MIN_AGE_SECS: i64 = 14 * 86_400;
  pub const PENDING_EXPIRY_SECS: i64 = 30 * 86_400;
  pub const TRUNCATION_NOTICE: &str = "… *(truncated — soul.md exceeds token budget)*";

  #[derive(Debug)]
  pub enum SoulError {
      MissingFrontmatter(PathBuf),
      UnterminatedFrontmatter(PathBuf),
      MissingSchemaVersion(PathBuf),
      InvalidSchemaVersion { path: PathBuf, found: String },
      InvalidUpdatedAt { path: PathBuf, found: String },
      Io { path: PathBuf, source: io::Error },
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct Soul {
      pub path: PathBuf,
      pub schema_version: u32,
      pub updated_at: i64,
      pub stable: String,
      pub pending: String,
      pub raw: String,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct LCandidate {
      pub trait_text: String,
      #[serde(default)] pub why: String,
      #[serde(default)] pub sources: Vec<String>,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub first_seen: Option<i64>,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub last_seen: Option<i64>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct PendingEvaluation {
      pub promoted: Vec<LCandidate>,
      pub kept: Vec<LCandidate>,
      pub dropped: Vec<LCandidate>,
  }

  impl Soul {
      pub fn empty(path: PathBuf) -> Self;
      pub fn load(path: &Path) -> Result<Self, SoulError>;
      pub fn load_from_paths(paths: &Paths) -> Result<Self, SoulError>;
      pub fn save(&self) -> Result<(), SoulError>;
      pub fn set_sections(&mut self, stable: &str, pending: &str, now: i64);
      pub fn stable_for_prompt(&self) -> String;
      pub fn apply_maintenance(&mut self, promoted: &[LCandidate], kept: &[LCandidate], now: i64) -> Result<(), SoulError>;
  }

  pub fn estimate_tokens(s: &str) -> usize;
  pub fn is_bullet_line(line: &str) -> bool;
  pub fn truncate_soul_stable(s: &str) -> String;
  pub fn truncate_markdown_bullets(s: &str, max_tokens: usize, notice_budget: usize) -> String;
  pub fn levenshtein_chars(a: &str, b: &str) -> usize;
  pub fn trait_similarity(a: &str, b: &str) -> f64;
  pub fn format_l_candidates_markdown(candidates: &[LCandidate]) -> String;
  pub fn parse_l_markdown(s: &str) -> Vec<LCandidate>;
  pub fn merge_into_l(existing_markdown: &str, incoming: &[LCandidate]) -> String;
  pub fn evaluate_pending(pending_markdown: &str, now: i64) -> PendingEvaluation;
  ```

- [ ] **Step 1: 先写并运行场景 `#3`、`#8` 的 Rust 测试**

按本任务的集成验收清单先建两个测试文件。运行 `cargo test -p arbitrate-state --locked --test memory_soul soul_maintenance_preserves_custom_sections`，确认用例实际执行并因自定义章节未能保留而 FAIL。场景 `#8` 使用已交付的路径与记忆接口建立回归基线。

- [ ] **Step 2: 实现 `soul/{tokens,merge,maintenance}.rs` 与 `soul.rs`**

精确行为契约：
1. **共享围栏感知章节解析器**：`Soul::load` 与 `Soul::set_sections` 共用同一份 `split_markdown_sections(body)` 解析器：规范化 `\r\n` → `\n`，跟踪围栏代码块（` ``` ` / `~~~`）忽略围栏内 `## ` 行；标题边界匹配 `is_section_heading(line, "Stable")`（匹配 `"## Stable"` 接行尾/空白/`（`/`(`，不匹配 `## StableX`），`Pending` 同理。
2. **`Soul::load`**：仅 `ErrorKind::NotFound` 返回 `Soul::empty`；存在文件（含 0 字节）必须经 `frontmatter::split` 校验含 `schema_version: 1`；`updated_at` 缺省按 `0`，非合法 `i64` 返 `InvalidUpdatedAt`。
3. **非破坏性 `set_sections`**：空 `Soul`（`raw.is_empty()`）初始化 preamble 为 `"# User profile"`；若原文件仅有单节（如仅 `## Stable`）或全无该节，缺失的 `## Stable`/`## Pending` 按需追加；**所有其他用户自定义 `## <Custom>` 章节与 preamble 按原顺序逐字保留**；刷新 frontmatter 为 `schema_version: 1` + `updated_at: <now>`。
4. **`LCandidate` 精确 Markdown 模板**：
   ```markdown
   - **<trait_text>**
     - 来源 / why: <why>
     - sources: <去重排序后的逗号+空格分隔列表>
     - 首次观察：YYYY-MM-DD
     - 最近确认：YYYY-MM-DD
   ```
   空字段对应子项省略；多条候选以 `"\n\n"` 分隔；子项严格 2 空格缩进。
5. **`merge_into_l`**：`incoming.is_empty()` 原样返回；相似度 `>= 0.55` 合并（保已有 `trait_text`、并集排序 `sources`、非子串则 `"; "` 追加 `why`、`first_seen = min`、`last_seen = max`）；按 `(sources.len() desc, trait_text.len() desc, trait_text asc)` 排序；超 `MAX_PENDING_TOKENS (2000)` 调用 `truncate_markdown_bullets(&rendered, MAX_PENDING_TOKENS, TRUNC_NOTICE_BUDGET)`。

**集成验收清单（供 Step 1 编写测试）**

1. `tests/memory_soul.rs`（`#3`）：覆盖记忆写入/GC/归档/自动晋升/重启重读/`load_read_only` 零写盘；覆盖含自定义 `## Notes` 及围栏内 `## Stable` 示例的 `soul.md` 重载与 `apply_maintenance` 保留自定义段落、单节补全、60 条长 CJK bullet `<= MAX_SOUL_TOKENS + 5` 截断、`merge_into_l` 确定性与去重。
2. `tests/project_identity.rs`（`#8`）：覆盖 `canonical_project_root`（`..` + Unix symlink）、`normalize_canonical_path` Windows `\\?\` / `\\?\UNC\` 剥离（含 `#[cfg(windows)]` 真实目录检验）、`.arbitrate/project-id` 17 字节格式、无 `~/.seek`/`.seek` 回退、以及 §7 项目目录移动后 `memory` 跟随 `.arbitrate/project-id` 更新 `manifest.abs_path` 而 `assets`/`plans`/`checkpoints`/`subagents_index` 锚定新路径哈希隔离。
3. 场景 `#8` 的 hooks/MCP 授权语义由 [M2.3 Plan 6 的 `hooksconfig::TrustStore`](../../plans/m2-headless-agent.md) 承接。Plan 6 在 `crates/arbitrate-agent/tests/trust_store.rs` 增加 `project_move_requires_new_hooks_and_mcp_trust`，为原物理路径写入两个资源域的授权后移动项目并保持配置字节不变，断言新路径均需重新授权。M2.5 汇总 `#8` 时同时引用这项测试与本任务的路径测试。

- [ ] **Step 3: 运行测试验证 PASS**

Run: `cargo test -p arbitrate-state --locked --lib soul -- -q && cargo test -p arbitrate-state --locked --test memory_soul --test project_identity -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 3**

```sh
git add crates/arbitrate-state/src/soul.rs crates/arbitrate-state/src/soul/ crates/arbitrate-state/src/lib.rs crates/arbitrate-state/tests/memory_soul.rs crates/arbitrate-state/tests/project_identity.rs
git commit -m "feat(state): 实现soul.md非破坏读写与合并维护并补齐场景#3/#8验收测试"
```

---

### Task 4: 双层安全网检查点（`arbitrate-state::checkpoint`）+ 场景 `#4` 集成测试

**Files:**
- Modify: `crates/arbitrate-state/src/checkpoint.rs`（保留 `ChangeKind` / `ActionSummary` 原签名与 serde 契约）
- Create: `crates/arbitrate-state/src/checkpoint/git.rs`
- Create: `crates/arbitrate-state/src/checkpoint/file.rs`
- Create: `crates/arbitrate-state/tests/checkpoint.rs`（覆盖矩阵 `#4`）

**Interfaces:**
- Consumes: `arbitrate_core::paths::{Paths, ROOT_DIR_NAME, normalize_canonical_path}`, `crate::fs_atomic::*`
- Produces (`pub mod checkpoint` 完整公开契约):
  ```rust
  // 保留 M2.0 既有导出：ChangeKind, ActionSummary
  pub const SCHEMA_VERSION: u32 = 1;
  pub const ZERO_SHA: &str = "0";
  pub const GIT_REF_PREFIX: &str = "refs/arbitrate/checkpoints";
  pub const BINARY_SNIFF_BYTES: usize = 1024;
  pub const LABEL_MAX_CHARS: usize = 60;
  pub const MAX_JSONL_LINE_BYTES: usize = 4 * 1024 * 1024;

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct GitOutput { pub status: i32, pub stdout: String, pub stderr: String }

  pub trait GitRunner: Send + Sync {
      fn run(&self, cwd: &Path, args: &[&str]) -> io::Result<GitOutput>;
  }
  pub struct SystemGitRunner; // Command::new("git").current_dir(cwd).args(args)，无 shell 包装

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum CheckpointEventKind { Git, File }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct CheckpointEvent {
      pub kind: CheckpointEventKind,
      pub turn: u64,
      pub path: Option<PathBuf>,
      pub seq: u64,
      pub label: String,
  }

  pub trait CheckpointSink: Send + Sync {
      fn warn(&self, msg: &str);
      fn on_checkpoint(&self, _event: &CheckpointEvent) {}
  }
  pub struct NoopSink;

  pub struct CheckpointConfig {
      pub root: PathBuf,
      pub session_id: String,
      pub project_abs: PathBuf,
      pub cwd: PathBuf,
      pub keep_on_exit: bool,
      pub sink: Option<Arc<dyn CheckpointSink>>,
      pub git: Option<Arc<dyn GitRunner>>,
      pub clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct GitCheckpoint {
      pub schema_version: u32,
      pub turn: u64,
      pub ref_name: String,
      pub commit_sha: String,
      pub kind: ChangeKind,
      #[serde(default)] pub label: String,
      pub created_at: i64,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub head_before: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub branch: String,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Default)]
  pub struct RestoreOptions { pub turn: u64, pub dry_run: bool, pub force: bool }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct RestoreResult {
      pub checkpoint: GitCheckpoint,
      pub affected_files: Vec<String>,
      pub dry_run: bool,
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum FileEventKind { Create, Edit, Undo, Redo }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct FileEvent {
      pub schema_version: u32,
      pub seq: u64,
      pub path: String,
      pub before_sha: String,
      pub after_sha: String,
      #[serde(default)] pub binary: bool,
      pub created_at: i64,
      #[serde(default = "default_edit_kind")] pub kind: FileEventKind,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub undo_of: Option<u64>,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub tool: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub tool_call_id: String,
      #[serde(default)] pub cancelled: bool,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub before_mode: Option<u32>,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub after_mode: Option<u32>,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Default)]
  pub struct UndoOptions { pub path: Option<PathBuf>, pub count: usize, pub force: bool }
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct UndoResult { pub event: FileEvent, pub path: PathBuf, pub before_sha: String, pub restored: String }
  #[derive(Debug)]
  pub struct UndoOutcome { pub completed: Vec<UndoResult>, pub error: Option<CheckpointError> }

  #[derive(Debug, Clone, PartialEq, Eq, Default)]
  pub struct RedoOptions { pub path: Option<PathBuf>, pub count: usize, pub force: bool }
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct RedoResult { pub event: FileEvent, pub path: PathBuf, pub restored: String }
  #[derive(Debug)]
  pub struct RedoOutcome { pub completed: Vec<RedoResult>, pub error: Option<CheckpointError> }

  #[derive(Debug)]
  pub enum CheckpointError {
      NotConfigured,
      InvalidSessionId(String),
      InvalidTarget(PathBuf),
      InvalidSnapshot,
      RecoveryRequired(PathBuf),
      NoGitCheckpoints,
      TurnNotFound(u64),
      DirtyWorkingTree(String),
      NoUndoable(Option<PathBuf>),
      NoRedoable(Option<PathBuf>),
      BinaryFile(PathBuf),
      ExternalModification { path: PathBuf, op: &'static str },
      MissingAfterSha(PathBuf),
      MissingBlob { sha: String, path: PathBuf },
      InvalidSchemaVersion { path: PathBuf, line: usize, found: u32 },
      MissingSchemaVersion { path: PathBuf, line: usize },
      CorruptJson { path: PathBuf, line: usize, detail: String },
      LineTooLong { path: PathBuf, line: usize, limit: usize },
      GitCommand(String),
      Io(io::Error),
  }

  pub struct PendingSnapshot { /* opaque: manager, session, seq, verified target, lock */ }

  impl CheckpointManager {
      pub fn new(cfg: CheckpointConfig) -> Self; // 初始化 turn_armed = true
      pub fn session_id(&self) -> &str;
      pub fn project_abs(&self) -> &Path;
      pub fn checkpoint_dir(&self) -> Result<PathBuf, CheckpointError>;
      pub fn file_checkpoint_dir(&self) -> Result<PathBuf, CheckpointError>;
      pub fn on_pre_turn(&self);
      pub fn maybe_create_git(&self, summary: &ActionSummary);
      pub fn list_git_checkpoints(&self) -> Result<Vec<GitCheckpoint>, CheckpointError>;
      pub fn restore_git(&self, opts: RestoreOptions) -> Result<RestoreResult, CheckpointError>;
      pub fn prune_git(&self, before_epoch: i64) -> Result<usize, CheckpointError>;
      pub fn snapshot_file(&self, path: &Path, tool: &str, call_id: &str) -> Result<Option<PendingSnapshot>, CheckpointError>;
      pub fn finalise_snapshot(&self, snapshot: PendingSnapshot, after_bytes: &[u8]) -> Result<(), CheckpointError>;
      pub fn cancel_snapshot(&self, snapshot: PendingSnapshot) -> Result<(), CheckpointError>;
      pub fn file_events(&self) -> Result<Vec<FileEvent>, CheckpointError>;
      pub fn undo(&self, opts: UndoOptions) -> UndoOutcome;
      pub fn redo(&self, opts: RedoOptions) -> RedoOutcome;
      pub fn on_session_end(&self);
  }
  ```
- Internal persistence：
  ```rust
  // checkpoint/git.rs, <checkpoint-dir>/git-checkpoint-pending.json
  #[derive(Serialize, Deserialize)]
  #[serde(rename_all = "snake_case")]
  enum GitIntentOp { Create, Prune }

  struct GitCheckpointIntent {
      schema_version: u32,
      op: GitIntentOp,
      ref_name: String,
      old_oid: Option<String>,
      new_oid: Option<String>,
      record: GitCheckpoint,
  }

  // checkpoint/file.rs, <checkpoint-dir>/checkpoints/restore-pending.json
  struct RestoreFileState {
      exists: bool,
      sha256: Option<String>,
      mode: Option<u32>,
  }

  struct FileRestoreIntent {
      schema_version: u32,
      target_seq: u64,
      audit_event: FileEvent,
      before_state: RestoreFileState,
      after_state: RestoreFileState,
  }
  ```
  Git `op` 的 JSON 值为 `"create"` 或 `"prune"`。创建时 `old_oid = null`、`new_oid = record.commit_sha`，删除时相反。意图与记录的 `ref_name` 必须一致，Git 意图保存在 File CAS 清理范围之外。`target_seq` 等于 `audit_event.undo_of` 所引用的原始事件序号。不存在文件的状态用 `exists = false`、两个可空字段均为 `null`；存在文件的 `sha256` 是原始字节的 64 位小写 hex，Unix `mode` 是实际或预期权限位，非 Unix 为 `null`。

- [ ] **Step 1: 先写并运行检查点恢复测试**

按下方清单先写 `tests/checkpoint.rs`。分别运行 `cargo test -p arbitrate-state --locked --test checkpoint file_cas_undo_redo_roundtrip_and_new_write_truncates_redo_across_reload` 与 `cargo test -p arbitrate-state --locked --test checkpoint file_cas_recovers_after_index_publish_failure`，确认用例实际执行并分别因废弃事件进入候选、工作区修改后无法恢复索引而 FAIL。

同在实现前运行下方清单中的重启屏障、意图语义及严格读取用例。Git 意图通过 `prune_git` 或其他实际写入口协调。File CAS 意图通过 `undo` / `redo` 协调。坏意图用例检查 `RecoveryRequired` 和现场保留，避免仅通过查询入口遇到意图即报错而误判为已完成严格解析。

- [ ] **Step 2: 实现 `checkpoint/{git,file}.rs` 与扩展 `checkpoint.rs`**

关键不变量核对：
1. **Git 层**：
   - `CheckpointManager::new` 初始 `turn_armed = true`，构造零 I/O。所有入口在文件路径拼接、清理或启动 Git 前先按 [§2.1 会话 ID 规则](../../m2-state-schema.md) 验证 `session_id`，非法值返回 `InvalidSessionId` 或经后台入口告警。Git 和 File CAS 共用项目的独立稳定锁 `<project-dir>/.checkpoint.lock`，避免同一项目的创建、恢复、回放和清理交错。锁文件位于会话清理范围之外。统一顺序为先 OS 项目锁，再按需获取短期内部 `Mutex`，禁止持内部锁等待文件锁。捕获句柄只跨调用持有 OS 锁。提交或失败后释放锁，再调用外部 sink，允许回调查询历史。
   - `list_git_checkpoints` 离线只读，遇待恢复意图返回 `RecoveryRequired`，不启动 Git。严格读取要求引用名称匹配本会话与轮次，`commit_sha` 与非空 `head_before` 均为 40 或 64 位小写 hex。创建时校验 `stash create` 返回的完整 OID，以其长度确定零串长度。创建执行 `git update-ref <ref> <new_oid> <all_zero_oid>`，零串与新 OID 等长；删除执行 `git update-ref -d <ref> <expected_oid>`。restore 或 prune 前核实精确 ref 指向记录 OID，查询失败与引用不存在分开处理。[Git update-ref](https://git-scm.com/docs/git-update-ref)
   - 首次 `maybe_create_git` 用 `git rev-parse --is-inside-work-tree` 探测仓库，失败仅 warn-once。每次实际捕获前在锁内恢复未决 Git 操作，严格读取最新索引，下个编号取索引最大轮次与当前管理器已提交轮次的最大值加一。持有过旧内存状态的管理器也用此规则。解析或恢复失败时告警、停止本次快照，保留已有引用。
   - `label` 按 UTF-8 char 边界截断 ≤ 60 字符（超 60 则前 59 char + `"…"`）。
   - `git stash create` 输出空串（干净工作区）时放弃本次待用轮次，保持 `turn_armed = true`，跳过 `update-ref`、索引发布和回调。
   - `restore_git`：`turn == 0` 选最后一条；先 `git diff --name-only <commit>`（失败降级空列表），再在 `!force` 时执行 `git status --porcelain`（**fail-closed**：`Err` 或 `status != 0` 立即返回 `CheckpointError::GitCommand`，绝不当成干净树；stdout 非空返 `DirtyWorkingTree`），非 `dry_run` 执行 `git read-tree --reset -u <commit>`（不动 `HEAD`）。
   - `prune_git` 在 `before_epoch <= 0` 时返回 `Ok(0)`。对 `created_at < before_epoch` 的记录逐条校验并删除，命令失败且引用仍在时保留该记录并告警。
   - Git 引用变更前按 `GitCheckpointIntent` 原子写 `<checkpoint-dir>/git-checkpoint-pending.json`。随后变更 ref、原子更新索引、清除意图。重开或下一次操作持锁校验意图和对应索引。ref 已达期望状态时按需补齐索引，ref 与索引均保持前态时清除意图并允许重试，其他状态报 `RecoveryRequired` 并保留现场。只有确认索引提交后才更新内存轮次并发出回调。
2. **File CAS 层**：
   - **实际目标**：相对路径以配置的 `cwd` 解析。捕获对经词法归一化且位于项目根外的路径 `sink.warn` 并返回 `Ok(None)`，工具权限仍由工具层决定；项目内命中任意 `.arbitrate` 分量时静默返回 `Ok(None)`。两类跳过均不创建快照或索引。项目内的链接（Windows 含重解析点）、特殊文件或不合法的父目录返回 `InvalidTarget`。Undo/Redo 对显式目标及索引目标均严格验证，任何项目外、内部元数据路径或其他非法目标都在 `Outcome.error` 返回 `InvalidTarget`。用同一验证后的路径键记录和操作文件，替换或删除前重验实际父目录及目标身份。`force` 只放宽内容冲突。
   - **捕获与完成**：返回句柄前按完成态的最长摘要和模式预检序列化行长度，通过后写前态 blob，提交 `after_sha == ""` 的事件。`PendingSnapshot` 绑定管理器、会话、目标与 `seq`，持有 OS 项目锁直到消费或丢弃。`finalise_snapshot` 和 `cancel_snapshot` 校验归属并复用句柄已持有的锁，无第二次 `lock()`。完成时确认实际磁盘后态与输入匹配，区分工具刚提交的原子替换与其他来源的路径变化，然后依次保存后态 blob、原子提交索引。前态或后态的前 1 KiB 命中 NUL 时标记 `binary = true`，跳过对应侧 blob。校验实际路径身份及前态仍与快照一致后方可取消并写 `cancelled = true`；句柄自行丢弃仅释放锁，保留未完成记录。
   - **M2.2 Plan 5 适配**：保留 `arbitrate_tools::callbacks::Snapshotter` 的 M2.0 签名。每次 `write` / `edit` 调用独立持有 `Option<PendingSnapshot>`，工具在首次可能改动目标前标记已开始写入。成功时适配器消费句柄完成快照。写前中止且能确认零改动时，适配器 `Drop` 调 `cancel_snapshot`；写中失败、完成失败或无法确认时只释放句柄并保留未完成记录。取消错误经 sink 告警并保留记录。
   - **索引验证与回放**：加载和写入均执行 4 MiB 行限。严格验证 v1、正且递增的 `seq`、有效路径、必填的 `before_sha` / `after_sha`、摘要为 64 位小写 hex 或指定位置的 `ZERO_SHA`，以及审计引用指向较早、同路径的原始事件。缺少任一摘要键属于索引损坏，返回 `CorruptJson`。仅未完成的 `Create/Edit` 可显式写入空 `after_sha`，含取消行。完成的 `Create/Edit` 将同路径已撤销事件永久标为已废弃，已废弃事件保留用于查询。取消的事件不改变历史。按记录次序应用 Undo 和 Redo，拒绝重复转移和复活废弃事件。
   - **未完成捕获与重启**：未取消且 `after_sha == ""` 的事件会阻止同一会话、同一路径的新捕获和 Undo/Redo，返回 `MissingAfterSha`。只允许仍持有原句柄的调用按前述规则取消。丢弃句柄或进程退出后，重开继续保留屏障，直到该会话的 File CAS 历史按正常清理规则移除。选择 `keep_on_exit` 会同时保留屏障。其他路径仍可按各自历史恢复。指定路径时先检查该路径的屏障。未指定路径时，Undo 在已应用和未完成的原始事件中按最大 `seq` 选取，Redo 按最小可重做 `seq` 选取。两者均在修改前检查选中路径的屏障，报错时停止且保留先前完成项。无候选按现有空历史错误处理，`count = 0` 等同一步。
   - **恢复前置条件**：未完成事件返回 `MissingAfterSha`，二进制事件返回 `BinaryFile`。两者在 `force` 下同样拒绝恢复。Undo 校验磁盘状态与原事件后态相符，Redo 校验与前态相符。重读写入所需 blob 并核对内容摘要。缺失仅对应 `ZERO_SHA`，空文件取真实 SHA-256。以 `ZERO_SHA` 为目的状态时删除已验证目标。Unix 覆盖普通文件时保留其当前权限；重建已不存在文件时使用相应快照的模式，缺省使用普通创建的 `0644` 基准并应用 umask。使用 Task 1 的工作区原子写，既有父目录权限保持原值。
   - **工作区和索引的一致性**：每一步 Undo/Redo 都在项目锁内记录实际观测的 `before_state`，包括 `force` 接受外部内容变化时。以原始事件对应方向的摘要确定 `after_state`。需要写文件时，复用 Task 1 的准备步骤，同步临时文件并读取实际 Unix 权限（包括默认创建权限受 umask 影响的结果）。校验完整审计行的 4 MiB 上限后，原子写私有 `<checkpoint-dir>/checkpoints/restore-pending.json`（`FileRestoreIntent`），随后发布已准备的文件或删除目标，原子发布含审计行的索引，再清除意图。
   - **File CAS 意图的语义校验**：显式恢复或持久化操作开头在项目锁内协调遗留意图。任何补写或清除前，先严格读取意图和索引，再验证下列关系。意图格式非法或任一关系不符合即返回 `RecoveryRequired`；索引行本身的版本、结构或长度错误沿用索引错误。两种情况均保留工作区、意图、索引和 blob。
     - `target_seq` 对应同一索引里较早、已完成、未取消的非二进制 `Create/Edit`。审计事件为 v1、`kind` 是 `Undo` 或 `Redo`，`undo_of == Some(target_seq)`，路径键与原始事件逐字相等，且 `binary`、`cancelled` 均为 `false`。
     - 按审计事件之前的索引前缀回放。该方向必须是目标事件在该前缀下的合法转移，且同路径无未完成屏障。审计序号是该前缀的最后序号加一。审计如果已经发布，须与索引末行逐字段相等；相同序号的不同记录或审计之后的额外记录均视为冲突。
     - 审计的 `before_sha` / `after_sha` 和模式字段分别等于两侧意图状态的摘要和模式。文件不存在时，审计摘要记为 `ZERO_SHA`，模式省略。Undo 的结束摘要必须等于原始事件的 `before_sha`，Redo 等于 `after_sha`。Unix 覆盖的结束模式等于实际开始模式，重建的结束模式等于对应快照的模式。没有历史模式时，重建权限只能包含 `0o644` 中的位，恢复按意图记录的实际生效值比较磁盘状态。开始状态记录操作当时的实际值，允许与历史预期不同。
   - **通过语义校验后的协调**：比较工作区的当前存在性、摘要和 Unix 模式，按以下规则处理。进程重开时使用同一协议。
     - 工作区达到结束状态且审计已发布，只清除意图。达到结束状态且索引仍缺该审计，则补发一次再清除。
     - 审计尚未发布且工作区保持开始状态，清除意图并允许重试。如果开始与结束状态一致，按已达结束状态处理。
     - 状态或历史不匹配时报 `RecoveryRequired`，保留意图及现有数据。查询入口发现待恢复意图时报告该状态，保持只读。
   - **批量和清理**：只将已确认发布审计的步骤计入 `completed`，首次错误后停止后续步骤。会话清理持同一项目锁，先处理 File CAS 待恢复意图。协调失败（包括 `RecoveryRequired`）经 `sink.warn` 报告并提前返回，保留意图、索引和 blob。仅协调成功且非 `keep_on_exit` 时清理 File CAS 目录和缓存，保留 Git 索引、引用和稳定锁。按上述流程验证进程中断及 I/O 失败恢复。

**集成验收清单（供 Step 1 编写测试）**

- Git：保留每轮一次、恢复轮次、损坏索引、非仓库、干净工作区、restore 状态检查、prune 的原有用例。补测引用归属失配、引用变更后索引发布失败、同一管理器重试与同会话双管理器续接编号。离线列表覆盖 40/64 位小写 OID、坏 OID 与 GitRunner 零调用；写入口用替身逐参数断言两种 OID 长度的创建和删除。
- File CAS：保留 blob 去重、创建与编辑 undo/redo、外部修改、二进制、缺失 blob、批量部分成功、并发序号与保留/清理的原有用例。
- `file_cas_undo_redo_roundtrip_and_new_write_truncates_redo_across_reload`：先 `A → B → C`、撤销至 `B`、再写 `D`，重开后依次撤销至 `B` 和 `A`，废弃的 `B → C` 无法再被选中。
- `file_cas_recovers_after_index_publish_failure`：注入工作区修改成功而索引发布失败，重开后的下一次修改操作先补发一次审计。分别覆盖工作区未修改、审计已发布但意图未清、工作区出现第三种状态。断言重试行为、报错、文件字节与审计行数。
- 持句柄期间另一管理器等待，完成或取消后立即释放，验收完成和取消均不重入 OS 锁。错配句柄、未知引用或损坏 blob 保持目标原样。未完成事件同路径阻塞、不同路径可选，普通与 force 均一致；Plan 5 验收写前失败取消、写中失败保留未完成以及取消后 redo 仍可用。模拟会话收尾的恢复冲突，断言告警且意图、索引、blob 均未删除。
- 丢弃捕获句柄后销毁并重开同一会话。用含历史的路径断言新捕获、定向 Undo/Redo 均返回 `MissingAfterSha`，工作区和历史字节不变，另一条路径仍可恢复。验证 `keep_on_exit` 后屏障仍在，普通会话清理后重开该路径可重新捕获。分别用缺失 `before_sha` 或 `after_sha` 的索引行断言 `CorruptJson`，并用显式空 `after_sha` 验证真正未完成的捕获屏障。
- `GitCheckpointIntent` 分别省略 `old_oid`、`new_oid` 并断言拒绝，合法创建的 `old_oid: null` 和合法删除的 `new_oid: null` 分别成功。无效 fixture 须保留原意图和索引，且替身观察不到 Git 引用修改。
- `FileRestoreIntent` 在 `before_state`、`after_state` 分别省略 `sha256` 和 `mode`，逐例断言拒绝。用撤销创建、重做创建分别验收结束、开始状态不存在时两个字段显式为 `null`，Windows 另覆盖存在状态的 `mode: null`。外层以及两个嵌套对象分别用原始 JSON 验证重复键，其他严格读取用例按 Task 1 总规则覆盖。
- 在工作区已匹配意图自报结束状态时，用结构合法但路径、方向、原始序号、审计序号或目标摘要不符的意图断言 `RecoveryRequired`。另覆盖审计与状态的模式失配及索引中相同序号却不同内容的审计行。逐例断言工作区、索引、blob 和意图字节原样。正例覆盖 `force` 开始状态不同于历史记录后恢复成功。Unix 用独立测试子进程设置 umask，验证缺省模式的重建以实际生效权限恢复成功。
- 验收捕获的项目内 `.arbitrate` 静默 `Ok(None)`、项目外 `Ok(None)` 且一次告警，两者零快照写入。非法 ID、链接、非普通目标以及 Undo/Redo 的非法显式或索引目标返回明确错误。Unix 覆盖 `0600`、`0755` 和重建模式；Windows 验证重解析点守卫及只读清理。

- [ ] **Step 3: 运行测试验证 PASS**

Run: `cargo test -p arbitrate-state --locked --test checkpoint --test contracts -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 4**

```sh
git add crates/arbitrate-state/src/checkpoint.rs crates/arbitrate-state/src/checkpoint/ crates/arbitrate-state/tests/checkpoint.rs
git commit -m "feat(state): 实现Git轮次快照与File CAS双层检查点及场景#4测试"
```

---

### Task 5: 技能解析/三层加载与遥测统计（`arbitrate-state::skill` & `arbitrate-state::skillstats`）

**Files:**
- Create: `crates/arbitrate-state/src/skill.rs`
- Create: `crates/arbitrate-state/src/skillstats.rs`
- Modify: `crates/arbitrate-state/src/lib.rs`

**Interfaces:**
- Consumes: `arbitrate_core::frontmatter::{split, FrontmatterError}`, `arbitrate_core::paths::{Paths, ROOT_DIR_NAME}`, `crate::fs_atomic::*`
- Produces (`pub mod skill` 与 `pub mod skillstats` 完整公开契约):
  ```rust
  // === skill ===
  pub const INSTALL_SIDECAR_NAME: &str = ".install.json";
  pub const INSTALL_SCHEMA_VERSION: u32 = 1;
  pub const SOURCE_LABEL_PROJECT: &str = "project .arbitrate";
  pub const SOURCE_LABEL_USER: &str = "user ~/.arbitrate";
  pub const SOURCE_LABEL_BUILTIN: &str = "builtin";

  pub fn is_valid_skill_name(name: &str) -> bool; // ^[a-z][a-z0-9-]*$

  #[derive(Debug)]
  pub enum SkillError {
      Frontmatter { source: String, err: FrontmatterError },
      MissingName { source: String },
      InvalidName { source: String, name: String },
      MissingDescription { source: String },
      InvalidInstallSidecar { path: PathBuf, detail: String },
      Io { path: PathBuf, source: io::Error },
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum SkillType { SingleFile, Package, Builtin } // as_str() -> "single-file" | "package" | "builtin"

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct InstallRecord {
      pub schema_version: u32,
      pub name: String,
      pub source_type: String, // "local" | "git" | "https"
      pub source: String,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub subpath: Option<String>,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub resolved_commit: Option<String>,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub sha256: Option<String>,
      pub installed_at: i64,
      pub updated_at: i64,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct Skill {
      pub name: String,
      pub description: String,
      pub body: String,
      pub source: String,
      pub kind: SkillType,
      pub version: String,
      pub license: String,
      pub author: String,
      pub keywords: Vec<String>,
      pub allowed_tools: Vec<String>,
      pub extra: BTreeMap<String, String>,
      pub install_source: Option<InstallRecord>,
  }

  #[derive(Debug, Clone, Default)]
  pub struct LoadOptions {
      /// `None` 默认 `"."`
      pub project_dir: Option<PathBuf>,
      /// `None` 默认 `Paths::resolve().ok().map(|p| p.user_skills())`（home 不可得时静默跳过）
      pub user_skills_dir: Option<PathBuf>,
  }

  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct LoadStats {
      pub by_source: BTreeMap<String, usize>,
      pub errors: Vec<String>,
  }
  impl LoadStats { pub fn format_load_summary(&self) -> String; }

  pub struct SkillSet { /* insertion-ordered map + shadowed map */ }
  impl SkillSet {
      pub fn new() -> Self;
      pub fn add(&mut self, skill: Skill) -> bool;
      pub fn get(&self, name: &str) -> Option<&Skill>;
      pub fn shadowed(&self, name: &str) -> &[String];
      pub fn list(&self) -> Vec<&Skill>;
      pub fn len(&self) -> usize;
      pub fn is_empty(&self) -> bool;
      pub fn manifest(&self) -> String;
  }

  pub fn parse(data: &[u8], source: &str) -> Result<Skill, SkillError>;
  pub fn load(opts: &LoadOptions) -> (SkillSet, LoadStats);
  pub fn load_builtins() -> SkillSet;
  pub fn read_install_record_strict(path: &Path) -> Result<InstallRecord, SkillError>;
  pub(crate) fn find_package_entry_file(dir: &Path) -> Result<(Option<PathBuf>, Option<String>), io::Error>;

  // === skillstats ===
  pub const SCHEMA_VERSION: u32 = 1;
  pub const PROVIDER_DISTILL_AUTO: &str = "distill-auto";
  pub const MAX_ENTRY_BYTES: usize = 3072;
  pub const FUNNEL_STAGE_ORDER: &[&str] = &["L0", "L1", "shape", "evidence", "L2", "L3", "L4"];

  #[derive(Debug)]
  pub enum StatsError {
      InvalidSchemaVersion(u32),
      EmptySkill,
      EntryTooLarge { bytes: usize, limit: usize },
      Serialize(serde_json::Error),
      Io(io::Error),
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct StatsEntry {
      pub schema_version: u32,
      pub ts: i64,
      pub skill: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub session_id: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub project_id: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub model: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub provider: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub stage: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub verdict: String,
  }

  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct StatsReadReport {
      pub entries: Vec<StatsEntry>,
      pub corrupt_lines: usize,
      pub warnings: Vec<String>,
  }

  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct SkillCallAgg {
      pub count: u64,
      pub last_used: i64,
      pub top_model: String,
      pub top_provider: String,
      pub models: BTreeMap<String, u64>,
      pub providers: BTreeMap<String, u64>,
  }

  pub type FunnelAgg = BTreeMap<String, BTreeMap<String, u64>>;

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct IdleSkillRow {
      pub name: String,
      pub source: String, // 透传 `sk.source`
      pub last_used: Option<i64>,
  }

  pub struct StatsWriter { /* path + in-process Mutex */ }
  impl StatsWriter {
      pub fn new(path: PathBuf) -> Self; // 零 I/O（符合 --no-save）
      pub fn path(&self) -> &Path;
      pub fn append(&self, entry: StatsEntry) -> Result<(), StatsError>;
  }

  pub fn read_stats(path: &Path) -> Result<StatsReadReport, io::Error>;
  pub fn aggregate_calls(entries: &[StatsEntry], since_secs: Option<i64>, now: i64) -> BTreeMap<String, SkillCallAgg>;
  pub fn aggregate_funnel(entries: &[StatsEntry], since_secs: Option<i64>, now: i64) -> FunnelAgg;
  pub fn idle_skills(set: &SkillSet, entries: &[StatsEntry], window_secs: i64, now: i64) -> Vec<IdleSkillRow>;
  ```

- [ ] **Step 1: 先写并运行技能加载和遥测测试**

在对应模块加入 `manifest_excludes_body_and_flattens_description` 与 `stats_writer_rejects_unknown_schema_without_writes`。前者断言多行描述展平、正文不进入 manifest，后者提交非 v1 记录并断言错误、遥测目录保持原样。分别运行 `cargo test -p arbitrate-state --locked --lib skill::tests::manifest_excludes_body_and_flattens_description` 和 `cargo test -p arbitrate-state --locked --lib skillstats::tests::stats_writer_rejects_unknown_schema_without_writes`，确认两个目标用例均实际执行并因对应行为缺失而 FAIL。另运行 `cargo test -p arbitrate-state --locked --lib skillstats::tests::stats_rejects_empty_skill_on_write_and_skips_on_read`。该用例要求写入空名时零建目录，读取混入空名的 fixture 时只记一次损坏和告警，其他有效行仍可读取。实现前应因空名被写入或读取时误保留而 FAIL。

- [ ] **Step 2: 实现 `crates/arbitrate-state/src/skill.rs` 与单元测试**

关键细节：
- 针对 `../../../assets/builtin-skills/` 下 4 个已适配的文件分别调用 `include_bytes!`，参数使用精确文件名。
- 目录扫描规则（对齐上游 `loader.go`）：按条目名字典序遍历；跳过 `.` 开头所有隐藏文件/目录（`.install.json`/`.stats.jsonl`/`.drafts`/`.stats.jsonl.lock`）；非目录仅解析 `.md` 文件（`SkillType::SingleFile`）；目录项经 `find_package_entry_file` 用 **`fs::read_dir(dir)` 精确匹配目录项原名 `"SKILL.md"` 与 `"skill.md"`**（杜绝 macOS/Windows 大小写不敏感 FS 误报）：二者均存在取 `SKILL.md` 并告警，均不存在记告警并跳过；读取旁路 `.install.json` 复用 `read_install_record_strict`（缺失为 `None`，损坏/未知版本向 `LoadStats.errors` 追加告警但不阻断加载）。
- `read_install_record_strict(path)`：校验存在、合法 JSON、`schema_version == 1`、`is_valid_skill_name(&rec.name)`、`matches!(rec.source_type.as_str(), "local" | "git" | "https")`、非空 `source`。
- `SkillSet::manifest()`：规范化描述中的 `\r\n` 与 `\n` 为 `" "`，严格对齐上游模板，永不含 `body`，空集合返 `""`。
- 单元测试覆盖上游 `skill_test.go`（16 项）与 `loader_test.go`（13 项）全部场景。

- [ ] **Step 3: 实现 `crates/arbitrate-state/src/skillstats.rs` 与单元测试**

关键细节：
- **跨平台并发追加**：`StatsWriter::new(path)` 零 I/O；首次 `append()` 懒调用 `ensure_private_dir(parent)` 并打开同目录旁路锁 `<file_name>.lock`（`OpenOptions::new().read(true).write(true).create(true)`，**无 `.truncate(true)`**，保证 Windows `LockFileEx` 具备 `GENERIC_READ | GENERIC_WRITE` 不触发 `ERROR_ACCESS_DENIED`；且文件名以 `.` 开头自动被 `skill::load` 跳过），在进程内 `Mutex` + OS `File::lock()` 短锁下以 `O_CREATE | O_APPEND | O_WRONLY`（Unix `0600`）单次写入 `.stats.jsonl`（行长 `> 3072` 返 `EntryTooLarge`）。**不锁 `.stats.jsonl` 本体**，杜绝 Windows 强制锁阻塞并发 `read_stats`。
- `append` 在创建目录和锁文件前先校验 v1，失败返回 `StatsError::InvalidSchemaVersion(found)`。再校验 `!entry.skill.is_empty()`，失败返回 `StatsError::EmptySkill`。
- `read_stats`：缺失文件返回空报告，空白行跳过。坏 JSON、缺失或非 v1 的版本以及缺失或空字符串 `skill` 都是坏行，每行只计一次 `corrupt_lines` 和一条告警，继续读取合法行。
- 单元测试覆盖：首次写懒建目录、构造零 I/O、顺序保持、16 写线程 × 50 次 + 4 读线程并发零交错零报错、`> 3072` 拒绝、`distill-auto` 漏斗往返与常规统计排除、坏行、未知版本与空技能名跳过计数告警、窗口过滤、空闲技能排序。

- [ ] **Step 4: 运行测试验证 PASS**

Run: `cargo test -p arbitrate-state --locked --lib skill -- -q`
Expected: PASS。

- [ ] **Step 5: 提交 Task 5**

```sh
git add crates/arbitrate-state/src/skill.rs crates/arbitrate-state/src/skillstats.rs crates/arbitrate-state/src/lib.rs
git commit -m "feat(state): 实现skill三层加载与skillstats容错遥测统计"
```

---

### Task 6: 技能包管理（`arbitrate-state::skillmgr`）、场景 `#6`（Plan 3 域）损坏输入验收、全量门禁与三平台 CI 签收

**Files:**
- Modify: `crates/arbitrate-state/src/skillmgr.rs`（保留 M2.0 `FetchError`/`TarballFetcher`/`GitFetchRequest`/`GitFetchResult`/`GitFetcher` 导出）
- Create: `crates/arbitrate-state/src/skillmgr/archive.rs`
- Create: `crates/arbitrate-state/src/skillmgr/stage.rs`
- Create: `crates/arbitrate-state/src/skillmgr/manage.rs`
- Create: `crates/arbitrate-state/src/skillmgr/create.rs`
- Create: `crates/arbitrate-state/src/skillmgr/draft.rs`
- Create: `crates/arbitrate-state/tests/skill_and_mgr.rs`
- Create: `crates/arbitrate-state/tests/corruption_state.rs`（覆盖矩阵 `#6` 属于 Plan 3 的全部状态域）
- Acceptance updates（CI 全绿后）: `docs/MIGRATION.md`, `docs/archive/m2-plan3-memory-checkpoint-skill/README.md`

**Interfaces:**
- Consumes: `arbitrate_core::paths::{Paths, ROOT_DIR_NAME}`, `crate::fs_atomic::*`, `crate::skill::*`
- Produces (`pub mod skillmgr` 完整公开契约):
  ```rust
  // 保留 M2.0 既有导出：FetchError, TarballFetcher, GitFetchRequest, GitFetchResult, GitFetcher
  pub const STAGING_DIR_PREFIX: &str = "arbitrate-skill-staging-";
  pub const MAX_PACKAGE_FILES: usize = 200;
  pub const MAX_ARCHIVE_ENTRIES: usize = 1024;
  pub const MAX_ARCHIVE_EXTRACTED_BYTES: u64 = 32 * 1024 * 1024;
  pub const BODY_PREVIEW_CHARS: usize = 500;
  pub const DRAFTS_DIR_NAME: &str = ".drafts";
  pub const DRAFT_SIDECAR_NAME: &str = ".distill.json";
  pub const DRAFT_STATUS_REVIEWABLE: &str = "reviewable";
  pub const DRAFT_STATUS_WEAK: &str = "weak";
  pub const DRAFT_STATUS_NO_SIDECAR: &str = "(no sidecar)";
  pub const DEFAULT_DRAFT_TTL_SECS: i64 = 14 * 86_400;
  pub const DEFAULT_MAX_DRAFTS: usize = 10;

  #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
  pub enum SourceType { #[default] Auto, Local, Git, Https }

  #[derive(Debug)]
  pub enum SkillMgrError {
      InvalidInput(String),
      InvalidName(String),
      NameMismatch { expected: String, actual: String },
      AlreadyExists(PathBuf),
      NotFound(String),
      BuiltinProtected(String),
      MissingSidecar(PathBuf),
      InvalidSidecar { path: PathBuf, detail: String },
      InvalidSkill(String),
      Fetch(FetchError),
      ChecksumMismatch { expected: String, actual: String },
      UnsafeArchivePath(String),
      ArchiveLimitExceeded(String),
      UnsupportedArchive(String),
      UnknownStageId(String),
      StageBusy(String),
      ReservedMetadata(PathBuf),
      RecoveryRequired(PathBuf),
      PublishRollback { publish: io::Error, rollback: io::Error, backup: PathBuf },
      StageDigestMismatch { stage_id: String },
      Io { path: Option<PathBuf>, source: io::Error },
  }

  pub struct StageOptions {
      pub source: String,
      pub source_type: SourceType,
      pub name: Option<String>,
      pub subpath: Option<String>,
      /// 仅当用户显式固定 `--sha256` 时设置；未固定时为 `None`（保障后续 `update` 可拉取新版归档）
      pub sha256: Option<String>,
      pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
      pub git_fetcher: Option<Arc<dyn GitFetcher>>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct StagePreview {
      pub stage_id: String,
      pub name: String,
      pub description: String,
      pub source: String,
      pub source_type: SourceType,
      pub subpath: Option<String>,
      pub sha256: Option<String>,
      pub resolved_commit: Option<String>,
      pub files: Vec<String>,
      pub body_preview: String,
      pub content_digest: String,
  }

  #[derive(Debug, Clone, Default)]
  pub struct CommitOptions {
      pub expected_name: Option<String>,
      pub expected_source: Option<String>,
      pub expected_content_digest: Option<String>,
      pub project: bool,
      pub project_dir: Option<PathBuf>,
      pub user_dir: Option<PathBuf>,
      pub force: bool,
      pub now: Option<i64>,
      pub preserve_installed_at: Option<i64>,
  }

  pub struct InstallOptions {
      pub stage: StageOptions,
      pub project: bool,
      pub project_dir: Option<PathBuf>,
      pub user_dir: Option<PathBuf>,
      pub force: bool,
      pub now: Option<i64>,
      pub preserve_installed_at: Option<i64>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct InstallResult { pub name: String, pub dir: PathBuf, pub source_type: SourceType, pub warnings: Vec<String> }

  pub struct UninstallOptions<'a> {
      pub name: String,
      pub user_dir: Option<PathBuf>,
      pub builtins: Option<&'a SkillSet>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct UninstallResult { pub name: String, pub path: PathBuf }

  pub struct UpdateOptions {
      pub name: String,
      pub user_dir: Option<PathBuf>,
      pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
      pub git_fetcher: Option<Arc<dyn GitFetcher>>,
      pub now: Option<i64>,
  }

  pub struct UpdateAllOptions {
      pub user_dir: Option<PathBuf>,
      pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
      pub git_fetcher: Option<Arc<dyn GitFetcher>>,
      pub now: Option<i64>,
  }

  #[derive(Debug)]
  pub struct UpdateResult {
      pub name: String,
      pub path: Option<PathBuf>,
      pub error: Option<SkillMgrError>,
      pub warnings: Vec<String>,
  }

  #[derive(Debug, Clone, Default)]
  pub struct CreateOptions {
      pub name: String,
      pub description: String,
      pub into: Option<PathBuf>,
      pub project: bool,
      pub project_dir: Option<PathBuf>,
      pub user_dir: Option<PathBuf>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct CreateResult { pub name: String, pub dir: PathBuf }

  #[derive(Debug, Clone)]
  pub struct WriteProjectOptions {
      pub project_dir: Option<PathBuf>,
      pub name: String,
      pub md: Vec<u8>,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct DraftSource {
      #[serde(default, skip_serializing_if = "String::is_empty")] pub session_id: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub project_id: String,
      #[serde(default)] pub at: i64,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct FilterTraceEntry {
      pub stage: String,
      pub verdict: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub reason: String,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
  pub struct DraftGenerator {
      #[serde(default, skip_serializing_if = "String::is_empty")] pub model: String,
      #[serde(default, skip_serializing_if = "String::is_empty")] pub prompt_rev: String,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct DraftSidecar {
      pub schema_version: u32,
      pub created_at: i64,
      pub updated_at: i64,
      #[serde(default)] pub status: String,
      #[serde(default)] pub recurrence: u64,
      #[serde(default)] pub suggested_scope: String,
      #[serde(default, skip_serializing_if = "Vec::is_empty")] pub sources: Vec<DraftSource>,
      #[serde(default, skip_serializing_if = "Vec::is_empty")] pub evidence: Vec<String>,
      #[serde(default, skip_serializing_if = "Vec::is_empty")] pub filter_trace: Vec<FilterTraceEntry>,
      #[serde(default, skip_serializing_if = "Option::is_none")] pub generator: Option<DraftGenerator>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct DraftInfo {
      pub name: String,
      pub status: String,
      pub recurrence: u64,
      pub suggested_scope: String,
      pub created_at: i64,
      pub dir: PathBuf,
      pub sources: Vec<DraftSource>,
      pub filter_trace: Vec<FilterTraceEntry>,
      pub description: String,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct DraftDetail { pub info: DraftInfo, pub md: Vec<u8>, pub side: Option<DraftSidecar> }

  // StageStore（Drop 清理未提交暂存目录，discard 拒绝正在提交的 ID）
  impl StageStore {
      pub fn new() -> Self;
      pub fn stage(&self, opts: &StageOptions) -> Result<StagePreview, SkillMgrError>;
      pub fn peek(&self, stage_id: &str) -> Result<StagePreview, SkillMgrError>;
      pub fn read_staged_file(&self, stage_id: &str, rel_path: &str) -> Result<Vec<u8>, SkillMgrError>;
      pub fn commit(&self, stage_id: &str, opts: &CommitOptions) -> Result<InstallResult, SkillMgrError>;
      pub fn discard(&self, stage_id: &str) -> Result<(), SkillMgrError>;
  }

  // 顶层函数
  pub fn detect_source_type(source: &str) -> SourceType;
  pub fn split_ref_fragment(source: &str) -> (&str, Option<&str>);
  pub fn resolve_install_target(
      name: &str,
      project: bool,
      project_dir: Option<&Path>,
      user_dir: Option<&Path>,
  ) -> Result<PathBuf, SkillMgrError>;
  pub fn install(opts: &InstallOptions) -> Result<InstallResult, SkillMgrError>;
  pub fn uninstall(opts: &UninstallOptions<'_>) -> Result<UninstallResult, SkillMgrError>;
  pub fn update(opts: &UpdateOptions) -> Result<UpdateResult, SkillMgrError>;
  pub fn update_all(opts: &UpdateAllOptions) -> Result<Vec<UpdateResult>, SkillMgrError>;
  pub fn create(opts: &CreateOptions) -> Result<CreateResult, SkillMgrError>;
  pub fn write_project_skill(opts: &WriteProjectOptions) -> Result<PathBuf, SkillMgrError>;

  // DraftStore
  pub struct DraftStore { /* user_dir + clock */ }
  impl DraftStore {
      pub fn new(user_dir: PathBuf, clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>) -> Self;
      pub fn drafts_dir(&self) -> PathBuf;
      pub fn write_draft(&self, md: &[u8], side: DraftSidecar) -> Result<PathBuf, SkillMgrError>;
      pub fn list_all_drafts(&self) -> Result<Vec<DraftInfo>, SkillMgrError>;
      pub fn list_drafts(&self) -> Result<Vec<DraftInfo>, SkillMgrError>;
      pub fn read_draft(&self, name: &str) -> Result<DraftDetail, SkillMgrError>;
      pub fn delete_draft(&self, name: &str) -> Result<PathBuf, SkillMgrError>;
      pub fn strengthen_draft(
          &self,
          name: &str,
          src: DraftSource,
          extra_evidence: &[String],
          extra_trace: &[FilterTraceEntry],
      ) -> Result<DraftSidecar, SkillMgrError>;
      pub fn gc_drafts(&self, now: i64, ttl_secs: i64, max_drafts: usize) -> Result<Vec<String>, SkillMgrError>;
  }
  ```
- Internal persistence（`skillmgr/stage.rs`，`<target_parent>/.<name>.install-pending.json`）：
  ```rust
  struct InstallIntent {
      schema_version: u32,
      name: String,
      token: String,
  }
  ```
  `name` 必须是合法技能名且与意图文件名、当前持锁目标名逐字相等。`token` 恰为 32 位 ASCII 小写 hex。所有兄弟路径由已规范化的父目录、已验证名称与令牌派生。

- [ ] **Step 1: 先写并运行技能包和损坏输入测试**

按下方清单建 `skill_and_mgr.rs` 与 `corruption_state.rs`。运行 `cargo test -p arbitrate-state --locked --test skill_and_mgr reserved_install_metadata_is_rejected_before_preview`，确认测试实际执行且因来源元数据被误接收而 FAIL。发布错误使用 `stage.rs` 内仅 `#[cfg(test)]` 可见的私有文件操作替身，运行 `cargo test -p arbitrate-state --locked --lib skillmgr::stage::tests::commit_publish_failure_preserves_stage_and_target`，确认用例实际执行且因旧目标或原暂存未得到保留而 FAIL。

在实现前运行下方 `InstallIntent` 严格读取用例，通过实际 `update` 恢复入口检查坏意图的错误分流和现场保留。

- [ ] **Step 2: 实现 `skillmgr/{archive,stage,manage,create,draft}.rs` 并扩展 `skillmgr.rs`**

发布、恢复与损坏输入契约：
1. **统一名称校验**：`uninstall(opts.name)`、`update(opts.name)`、`StageOptions.name`（及最终解析名）、`resolve_install_target`、`create(opts.name)`、`write_project_skill(opts.name)`、`DraftStore` 全部在任何文件系统操作前强制 `is_valid_skill_name`。
2. **归档与子树拷贝安全（`archive.rs`）**：
   - `safe_join_archive_path(dest, raw_bytes)`：直接校验原始字节（tar `entry.path_bytes()` / zip `file.name().as_bytes()`，在 Unix 上也能截获 `\`）；拒绝 NUL 字节与前导 `/` 或 `\`；按 `/` 和 `\` 拆分分量：
     - **合法跳过**空分量（目录尾部 `/`）与单个 `"."` 分量（兼容标准 `tar -czf foo.tar.gz .` 生成的 `./` 与 `./SKILL.md`）；
     - **严格拒绝** `".."`、含 `:` 的任意分量（同时封堵 Windows 盘符与 NTFS ADS）、非 `"."` 分量的尾随 `.` 或 `' '`、以及 Win32 保留设备名（`CON`/`PRN`/`AUX`/`NUL`/`COM1..9`/`LPT1..9` 含上标 `¹²³` 与词干尾随空格，对齐 D07）；
     - 若规范化相对路径为空（如 `"."` / `"./"`）：对目录条目视为 no-op，对常规文件返 `Err(UnsafeArchivePath)`。
   - **明确统一的归档符号链接策略**：tar 仅提取 `Regular` / `Continuous` 与 `Directory`（**跳过** `Symlink`/`Link`/`Fifo`/`Char`/`Block`），zip 满足 `file.is_symlink() || file.unix_mode().is_some_and(|m| (m & 0o170000) == 0o120000)` 时**跳过**——确保绝不向磁盘写入符号链接；所有条目（含跳过项）均计入 `MAX_ARCHIVE_ENTRIES (1024)`；常规文件计入 `MAX_PACKAGE_FILES (200)`；单文件读取使用 `reader.take(remaining.saturating_add(1))`，读出 `> remaining` 立即返 `ArchiveLimitExceeded`（绝不静默截断）。
   - `strip_single_leading_dir`：将唯一顶层目录先停泊至 `<staging_parent>/unwrap` 再移入 `staging_dir`（彻底避免 `<dir>/<dir>/SKILL.md` 同名冲突）。
   - `copy_tree(src, dst)`：用 `symlink_metadata` 遍历，**跳过任意深度 `.git` 目录，拒绝任何符号链接与非目录/非常规文件**，拷贝过程中实时强制 `MAX_PACKAGE_FILES` 与 `MAX_ARCHIVE_EXTRACTED_BYTES`。
3. **Git 隔离暂存与统一清理**：
   - `stage` 调用 `GitFetcher::fetch_repo` 时传入独立目录 `staging_parent.join("git-checkout")`，成品放在 `staging_parent.join("pkg")`。`GitFetchRequest.url` 保留含 `#ref` 的原串。
   - 若指定 `opts.subpath`，先用 `safe_join_archive_path` 校验，再以 `symlink_metadata` 检查从 `checkout_dir` 到 `source_root` 的每一段（含首尾），全部须为真实目录。Git 适配器返回完整 checkout，子路径只由 state 应用一次。任何 Git 来源均通过安全 `copy_tree` 进入 `pkg`，应用第 2 项的 `.git`、链接、文件数与体积规则。
   - 暂存、发布残留与卸载使用 Task 1 的 `remove_entry_force`，清理链接时只删除条目本身。
4. **私有暂存与可重试提交（`stage.rs`、`manage.rs`）**：
   - 三种来源均在完成提取和顶层目录剥离后、加载 `SKILL.md` 或生成预览与摘要前，拒绝包根任何 ASCII 大小写变体的 `.install.json` 条目，目录、文件与链接均受约束。发现保留名时返回 `ReservedMetadata`。local 与 Git 在拷贝前用 `read_dir` 按实际条目名检查逻辑源根，该检查不跟随链接。归档扫描在跳过链接前记录保留名，并校验剥离顶层目录后的逻辑包根。用户级 sidecar 由提交生成，项目包内没有该记录。
   - `load_staged_skill` 复用 `skill::find_package_entry_file`。`compute_content_digest` 用 `symlink_metadata` 遍历（遇 symlink 返 `StageDigestMismatch`），按 `/` 规范相对路径排序，对各文件的 `(rel_path.len() u64 LE, rel_path, file.len() u64 LE, file_bytes)` 计算 SHA-256。`read_staged_file` 用 `safe_join_archive_path` 校验非空相对路径，逐段拒绝链接后读取。
   - **父目录与目标锁**：`commit`、`install` 先按用户或项目权限策略创建父目录，再规范化物理路径。若 `update` 或 `uninstall` 的父目录缺失，返回 `NotFound` 且不建目录或锁。父目录存在时用同一规范路径派生目标、意图、兄弟目录和稳定的 `.<name>.install.lock`。以读写、创建、无截断方式打开并用 OS `File::lock()`，释放时保留锁文件。同名包目录和单文件共享此锁。各入口在取得锁后先协调意图，再读取目标状态，并持锁到发布、回滚或卸载完成。`update` 将已持有的锁传给私有提交函数。
   - **`commit` 顺序**：
     1. 短暂查询 `stage_id` 以确定目标，释放暂存表锁后取得或复用目标锁。重读条目并用私有 RAII 守卫设为保留态，条目缺失返 `UnknownStageId`，条目已由另一提交保留返 `StageBusy`。`discard` 遇保留态也返 `StageBusy`。释放暂存表锁后，检查 `expected_name`、`expected_source` 并重算实际包摘要，先比对暂存记录，再校验 `expected_content_digest`。任何未消费的返回路径都由守卫解除保留，包括冲突、期望值不符、发布失败和回滚失败。暂存内容确认被篡改时由守卫消费并清理，返回 `StageDigestMismatch`。仅来参不符则保留原暂存，释放保留态。
     2. 持目标锁恢复该目标的中断事务，用 `symlink_metadata` 检查含悬空链接在内的目标状态。目标已存在且无 `force` 则返回 `AlreadyExists`。
     3. 原子写隐藏意图 `.<name>.install-pending.json`（`InstallIntent`，令牌取自 Task 1 的系统熵函数，熵失败在改动目标前返回），用该令牌派生同文件系统的 `.<name>.new.<token>` 与 `.<name>.bak.<token>`。在 new 中安全拷贝完整副本并校验摘要，保留原 `pkg`。用户包的 new 内生成私有 `.install.json`，本地来源记录绝对路径，预览保留原串，只有用户固定的 `sha256` 才落盘。项目包使用普通目录与文件权限。
     4. 以 `rename_with_retry` 发布。无旧目标时直接将 new 改名为目标；有旧目标且 `force` 时先将旧目标改名为 bak，再发布 new。失败时尝试恢复 bak、清理未发布的 new，保留原暂存供重试。回滚失败返回 `PublishRollback` 并保留备份和意图。
     5. new 改名为目标成功即为提交点。守卫确认发布后消费 `stage_id`，清理 bak、暂存父目录与意图；先清理 bak 再清除意图。发布后的清理失败仍返回成功，通过 `InstallResult.warnings` 报告，并由更新操作转交给 `UpdateResult.warnings`。未提交暂存由 `discard` 或 `Drop` 清理。
   - **持锁恢复**：严格验证已有意图的 schema、目标名和令牌，只处理该记录派生的兄弟条目。bak 存在且目标缺失时恢复旧目标；bak 与目标均存在时保留已发布目标，清除备份。最后清除未发布的 new 和意图。意图损坏、目标状态无法确认或恢复失败返回 `RecoveryRequired`，保留现场。连续恢复保持同一已选版本。
5. **`update`、`create`、`write_project_skill` 与 `DraftStore`**：
   - `update`：按请求名解析用户级目标，取目标锁并恢复后严格读取 `.install.json`。验证 `rec.name` 合法且与请求名完全一致，失配时在 fetch 或修改技能前返回 `InvalidSidecar`。使用 `stage.name = Some(rec.name.clone())` 保留原 `--name` 覆盖，使用 `preserve_installed_at = Some(rec.installed_at)` 保留首次安装时间。锁覆盖 sidecar 读取、拉取暂存和强制发布，全程复用持锁提交函数。
   - `uninstall`：在已取得的目标锁内先恢复，再选择目录包或单文件，按 Task 1 删除条目。即使目标暂时缺失，也先检查意图，避免把仅剩备份的技能误判为不存在。
   - `update_all`：由已安装目录与精确匹配 `.<name>.install-pending.json` 的合法文件名生成去重候选。候选发现只读文件名，无需先解析意图内容。逐个取得目标锁并恢复，之后才检查 sidecar；无待恢复意图的手动安装可跳过。内容损坏的意图保留现场，该项返回 `UpdateResult { error: Some(SkillMgrError::RecoveryRequired(path)), .. }`，不调用该项 fetcher，继续更新其他技能。
   - `create`（`project || into.is_some()` 时 `private_mode = false`）生成 `README.md` 使用 `arbitrate skill install ./<name>`（D18）；`write_project_skill` 使用 `private_mode = false` 仅写 `SKILL.md`。
   - `DraftStore` 使用 `private_mode = true`；`write_draft` 写 `.distill.json` 失败时 `remove_dir_all_force` 回滚新建草稿目录；`gc_drafts` 的 TTL 按 `updated_at`（回退 `created_at`）判定，上限淘汰按 `created_at` 最旧优先。

**验收清单（供 Step 1 编写测试）**

1. `tests/skill_and_mgr.rs` 覆盖：
   - `detect_source_type` 与 `split_ref_fragment` 全分支。
   - `StageStore`：`stage` → `peek`（校验不消费）→ `read_staged_file`（含穿越与中间 symlink 拒绝）→ `resolve_install_target` → `commit`；`AlreadyExists` 保留 `stage_id` 且后续带 `force = true` 可成功提交；正在保留的 `stage_id` 拒绝丢弃、已消费 ID 再提交返回 `UnknownStageId`；篡改暂存文件触发 `StageDigestMismatch` 并清理；`Drop` 自动清理未提交目录；500 Unicode char 预览截断；`> 200` 文件拒接。
   - `local` 安装（name 覆盖、非法名拒绝、无 `force` 冲突、`force` 替换含悬空符号链接检测、单文件拒接、`--project` 不写 `.install.json`、`.git` 跳过、symlink 拒绝）。
   - `git`（注入 `GitFetcher` 验证独立 `git-checkout` 隔离拷贝、`#ref` 透传与保留、`--subpath` 提升、中间 symlink & 穿越 `subpath` 拒绝、含只读 `.git/objects/*` 清理成功、`resolved_commit` 落盘）。
   - `https`（注入 `TarballFetcher` 验证标准 `./SKILL.md` tarball、扁平与同名嵌套 `<dir>/<dir>/SKILL.md` 单层剥离、`sha256` 匹配与不匹配零写盘、HTTP 错误、tar zip-slip `../../../../etc/pwned` / zip `../evil` / ADS `SKILL.md:stream` / symlink 跳过不落盘、超条目数与解压体积上限报错而非静默截断）。
   - `reserved_install_metadata_is_rejected_before_preview`：local、Git、HTTPS 均覆盖包根外来 `.install.json`、大小写别名及链接条目。归档使用含顶层目录的自有 fixture，有效包分别验收用户级生成可信记录与项目级无记录。
   - `commit_publish_failure_preserves_stage_and_target`（单元）：注入副本准备、sidecar 写入及目录发布失败，保持旧包和旧 sidecar，原 ID 仍可 `peek` 和成功重试；验证所有未消费错误路径均已解除保留态。另覆盖回滚失败留下备份及意图、重开后恢复，重复恢复不改变已选版本。
   - 同目标的安装、更新和卸载用 Rust 子进程与门闩检验串行。更新发现 sidecar 名称与请求不匹配时拒绝，fetcher 零调用，两个技能目录字节保持原值。
   - `uninstall`：目录包、单文件、有效与悬空链接、不存在、非法名称、保护 builtin。链接用例校验只删除条目，目标保持原样。单测缺失父目录返回 `NotFound` 且零建盘，以及已有父目录中从备份恢复后才卸载。
   - `update` & `update_all`（local 绝对路径刷新、git 保留 `#ref` 与 `--name` 覆盖、未固定 `sha256` 的 https 拉取新版成功、固定 `sha256` 校验、保留原 `installed_at` 更新 `updated_at`、无 sidecar 拒绝、`update_all` 跳过手动安装、从仅备份和意图的状态恢复后纳入候选、损坏意图即使无可见目标也记为单项错误、健康技能继续更新）。
   - `InstallIntent` 通过 `update` 验收 Task 1 的严格读取矩阵，含原始 JSON 的重复键、目标名失配和非法令牌。此意图没有可空字段。无效意图返回 `RecoveryRequired`，fetcher 零调用，目标、意图和派生兄弟条目的存在性及字节不变。
   - `create`（脚手架可被 `skill::parse` 加载、`README.md` 含 `arbitrate skill install`、拒重名/非法名/空描述、`--into`/`--project`）与 `write_project_skill`。
   - `DraftStore` 全套 15 项场景（含对 `skill::load` 不可见与 `.distill.json` 未知 `schema_version` 降级/报错边界）。
2. `tests/corruption_state.rs` 覆盖矩阵 `#6`（Plan 3 域全部 11 类损坏/版本异常）：
   - `memory/manifest.json`、`memory/memory.jsonl`（含超 4 MiB）、`memory/archived.jsonl`（含超 4 MiB）、`memory/observe-stats.json`、`dream-state.json`；
   - `.arbitrate/project-id` 畸形标记（16B 无换行 / 18B CRLF / 大写 hex / `../escape`）；
   - `soul.md`（0 字节 / 无 frontmatter / 缺 `schema_version` / `schema_version = 2` / 非法 `updated_at`）；
   - `checkpoints.jsonl`（含超 4 MiB）与 `checkpoints/index.jsonl`（含超 4 MiB）；
   - `<skill>/.install.json`（损坏 JSON / 未知 `schema_version` / 非法 `source_type`）；
   - `.stats.jsonl`（§1.5 / §5.2 特例）：混入损坏 JSON、缺失 `schema_version`、`schema_version = 99` 与 `skill = ""` 四行，断言 `corrupt_lines == 4`、`warnings.len() == 4` 且保留其余合法记录。

- [ ] **Step 3: 运行全量本地门禁验证并提交实现**

```sh
git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE assets/builtin-skills
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings
cargo test --workspace --locked -- -q
```
Expected: 全部通过，零告警，冻结资产零差异。再运行 `cargo test --locked --test dependency_graph --all-features -- -q`。默认与全特性两次检查确认 `arbitrate-state` 无禁止外部传递依赖且 `serde_json/preserve_order` 未启用。

```sh
git add crates/arbitrate-state/src/skillmgr.rs crates/arbitrate-state/src/skillmgr/ crates/arbitrate-state/tests/skill_and_mgr.rs crates/arbitrate-state/tests/corruption_state.rs
git commit -m "feat(state): 实现skillmgr私有暂存/归档安装/草稿箱及场景#6状态域损坏测试"
```

- [ ] **Step 4: 推送 `feat/m2plan3` 并等待三平台原生 CI 全绿**

```sh
git push -u origin feat/m2plan3
gh run list --repo bluetoblack9/JueHArbitrate --branch feat/m2plan3 --limit 5 --json databaseId,headSha,status,conclusion
```
等待冻结实现 SHA 的 `ubuntu-latest`、`macos-latest`、`windows-latest` 三个原生 job 全部 `completed / success`。

- [ ] **Step 5: 回写 `docs/MIGRATION.md` 与 `docs/archive/m2-plan3-memory-checkpoint-skill/README.md` 后创建目标为 `main` 的 PR**

1. 更新 `docs/MIGRATION.md` §3 `Plan 3` 行状态为 `CI 已通过（待合并，实现 SHA <sha>）`。
2. 编写 `docs/archive/m2-plan3-memory-checkpoint-skill/README.md`（记录实现 SHA、本地验证与三平台原生 CI 证据，注明 `#6` 由 Plan 2 `tests/corruption.rs` 与 Plan 3 `tests/corruption_state.rs` 分担，直接相对链接本计划原件与下方 §行为覆盖记录）。
3. 提交归档文档（含本计划文档），推送并在 GitHub 创建目标为 `main` 的 PR。确认 PR 最新 SHA 通过三平台原生检查和评审后，以 merge commit 合入。

---

## 行为覆盖记录（上游测试与设计锚点 → Rust 验收用例）

> 遵循 [docs/MIGRATION.md](../../MIGRATION.md) 约定：本文记录 Plan 3 覆盖的全部上游 Go 测试/设计锚点到 Rust 验收用例或已登记偏差的完整映射，供归档 README 与 M2.5 阶段收口直接汇总核对。

### 1. `internal/memory`（纯存储/GC/灵魂/合并/节奏子集，110 项上游锚点）

| 上游文件与锚点组 | 数量 | Rust 对应验收位置 | 偏差 / 负责阶段说明 |
|---|---:|---|---|
| `memory_test.go`（`ProjectID`、`IsValidProjectID`、`AtomicWrite`） | 3 | `fs_atomic` 单测 + `memory` 单测 + `tests/project_identity.rs` | 无偏差；`.arbitrate/project-id` 精确 17 字节格式（§7.1） |
| `project_test.go`（`LoadOrCreate`、重入保 `created_at`、目录移动恢复、CRUD、`TouchRecall`、`Index` 排序与稳定性、`Remove` 幂等、无效 pointer 修复、`AutoSourced` 观察/召回 ≥3 晋升） | 14 | `memory` 单测 + `tests/memory_soul.rs` + `tests/project_identity.rs` | 路径为 `<root>/projects/<id>/memory/`（§3.1），字段用 `created_at`/`updated_at`；`load_read_only` 严格零写盘 |
| `project_test.go`：`TestProject_CorruptJSONLLineIsDropped` | 1 | `tests/corruption_state.rs` | **有意收紧（D09 / §1.5 / §3.2）**：Rust 对 `memory.jsonl` 坏行/未知版本/超 4 MiB 一律 hard error，不静默丢行 |
| `archive_test.go`（`StaleSince` 初次置位/恢复清零/持续 ≥60d 且 `<0.1` 归档/浅陈旧与 `<60d` 不归档/恢复重置计时/`stale_since` 省略/空 `archived.jsonl`） | 9 | `memory` 单测 + `tests/memory_soul.rs` | **有意改进（§3.2）**：归档元数据独立落盘，事务在中断后可以幂等恢复 |
| `score_test.go`（PRD 4 组校准表、三时间戳最大值、未来时间截断、`Pinned`/7d/30d 宽限、恢复取消陈旧、无变化不重写磁盘） | 9 | `memory` 单测 + `tests/memory_soul.rs` | 公式完全一致：`(recall_count + 1) * exp(-age / half_life)`，额外防御 `half_life <= 0` |
| `soul_test.go`（缺失返回空、frontmatter + `## Stable`/`## Pending` 解析、单节、`Save` 往返与建目录） | 6 | `soul` 单测 + `tests/memory_soul.rs` + `tests/corruption_state.rs` | **有意收紧与增强（§3.4）**：已有 `soul.md` 强制校验 `schema_version: 1`；`set_sections` 保留用户自定义段落且围栏感知 |
| `soul_maintenance_test.go`（3 项目源 + 14d 晋升、年龄/源数不足保留、>30d 淘汰、`session:` 不计入、`ApplyMaintenance`、零时间保留） | 9 | `soul` 单测 + `tests/memory_soul.rs` | 完全对齐 |
| `merge_test.go`（Levenshtein ASCII/CJK、`TraitSimilarity` 0.55 阈值、`parseLMarkdown`/`FormatLCandidatesMarkdown` 往返、源/原因合并、`MergeIntoL` 排序/确定性/超限截断） | 27 | `soul` 单测 + `tests/memory_soul.rs` | 合并时同步维护 `first_seen = min`、`last_seen = max`，Pending 截断按 `MAX_PENDING_TOKENS (2000)` 执行 |
| `cadence_test.go`（存储/阈值/环境解析 8 项；Hook 集成 5 项） | 13 | `memory::cadence` 单测 + `tests/corruption_state.rs`（8 项）；Hook 异步触发 5 项归 **M2.3 Plan 6**（`arbitrate-agent::memory_hook`） | `dream-state.json` 损坏/未知版本按 D09 强一致报错（§3.5）；`hook.go` 归 Plan 6 |
| `tokens_test.go`（`estimateTokens` ASCII/CJK/混合、`truncateSoulStable` 全部 9 项、`isBulletLine`） | 14 | `soul::tokens` 单测 + `tests/memory_soul.rs` | 完全对齐 |
| `integration_test.go`（跨项目隔离、手改 `soul.md` 重载生效、预算验证；Hook 注入部分） | 5 | `tests/memory_soul.rs` + `tests/project_identity.rs`；Hook 注入联动归 **M2.3 Plan 6** | 存储与隔离在 Plan 3 验收，PrePrompt 注入在 Plan 6 联动验收 |

### 2. `internal/checkpoint`（18 项上游锚点）

| 上游锚点 | 数量 | Rust 对应验收位置 | 偏差 / 负责阶段说明 |
|---|---:|---|---|
| `TestGit_OnePerTurn`、`TestGit_NotARepoLogsOnce`、`TestGit_CleanWorkingTreeNoOp`、`TestGit_RestoreUnknownTurn`、`TestGit_RestoreDirtyRefuses` | 5 | `tests/checkpoint.rs` | Git ref 适配为 `refs/arbitrate/checkpoints/<sid>/<turn>`；`checkpoints.jsonl` 强制 `schema_version: 1`（§4），支持 `-resume` 续接 `turn_idx` 与 fail-closed `git status` |
| `TestGit_ReadOnlyBashSkipped`、`TestPermissionHook` | 2 | `checkpoint` 仅接收 `ChangeKind`（`Write`/`Edit`/`MutatingBash`）；`permission::Policy::set_on_destructive` 过滤只读 `bash`/`read` 归 **M2.2 Plan 4** | 按 M2.0 解耦契约 `state` 不依赖 `permission` |
| `TestFile_BlobDedup`、`TestFile_UndoRedoRoundTrip`、`TestFile_SessionEndCleanup`、`TestFile_SessionEndCleanup_KeepOnExit`、`TestFile_ExternalModificationRefused`、`TestFile_SkipsSeekDir`、`TestFile_BinaryDetected`、`TestFile_NilManagerSafe`、`TestFile_ConcurrentSnapshots`、`TestFile_UndoOfMissingBlob_NoCrash`、`TestSHASanity` | 11 | `tests/checkpoint.rs` + `checkpoint` 单测 | File CAS 排除项目根外及 `.arbitrate` 路径。未完成事件拒绝恢复，已废弃事件不再次入栈。部分结果与审计随持久化索引恢复 |

### 3. `internal/skill` & `internal/skillstats`（34 项上游锚点）

| 上游锚点 | 数量 | Rust 对应验收位置 | 偏差 / 负责阶段说明 |
|---|---:|---|---|
| `skill_test.go`（全部 16 项：`Parse` 前置/缺失/非法名/引号/BOM/inline & block list/block scalar/可选字段/`Extra`、`Set.Add` 遮蔽、`Manifest` 含空集） | 16 | `skill` 单测 + `tests/skill_and_mgr.rs` | 复用 `arbitrate_core::frontmatter::split`；`manifest()` 兼容 CRLF |
| `loader_test.go`（全部 13 项：4 内建技能、`project > user > builtin` 优先级、坏文件记错误不致命、`SKILL.md`/`skill.md` 大小写优先与告警、空包目录告警、单文件与目录包共存、忽略 `references/`、`.install.json` 旁路、`Type`、`FormatLoadSummary`） | 13 | `skill` 单测 + `tests/skill_and_mgr.rs` | 项目目录为 `.arbitrate/skills`；通过 `read_dir` 精确区分大小写 FS，修复上游 macOS/Windows 误报；`.install.json` 对齐 §5.1 |
| `skillstats_test.go`（全部 5 项：首次建目录、保序、16 线程 × 50 并发、省略空字段、漏斗往返）+ `skillcli/query_test.go` 聚合/坏行/空闲锚点 | 5+ | `skillstats` 单测 + `tests/corruption_state.rs` | **显式对齐 §5.2**：字段增加 `schema_version: 1`、时间用 `i64`、`skill` 字段名、`session_id`/`project_id`/`stage`/`verdict` 省略空串；坏行、未知版本与空技能名跳过并计数告警；旁路 `.stats.jsonl.lock`（`read+write`）避免 Windows 读锁与 `LockFileEx` 权限冲突 |

### 4. `internal/skillmgr`（68 项上游锚点）

| 上游锚点 | 数量 | Rust 对应验收位置 | 偏差 / 负责阶段说明 |
|---|---:|---|---|
| `skillmgr_test.go`（全部 14 项：来源自动检测、local 安装/重命名/冲突/`--force`/缺 `SKILL.md`/缺失源/`--project` 无 sidecar、卸载目录/单文件/不存在/保护 builtin） | 14 | `tests/skill_and_mgr.rs` | `StageStore` 引入私有 `stage_id` / `peek` / `read_staged_file` / `content_digest`（§5.1），来源包保留元数据校验、持锁准备副本及 `--force` 回滚恢复，入口统一校验技能名 |
| `git_test.go`（全部 7 项：默认分支、`#ref`、`--subpath`、缺 `SKILL.md`、缺失 subpath、坏 ref、坏 URL） | 7 | `tests/skill_and_mgr.rs`（注入 `GitFetcher` 替身） | 通过 M2.0 `GitFetcher` 保持零网络依赖；独立 `git-checkout` 无条件经安全 `copy_tree` 入 `pkg`、`#ref` 保留、`subpath` 逐段禁 symlink、`remove_dir_all_force` 兼容 Windows 只读 `.git` |
| `https_test.go`（全部 9 项：tar.gz / zip 解包、单顶层目录剥离、`sha256` 校验、缺 `SKILL.md`、HTTP 错误、zip-slip 防护） | 9 | `tests/skill_and_mgr.rs`（注入 `TarballFetcher` 替身） | 兼容 `./` 标准归档，加固 ADS/保留设备名拦截、tar/zip 符号链接跳过、1024 条目与 32 MiB 防截断解压上限、兄弟目录停泊剥离 |
| `update_test.go`（全部 10 项：local/git/https sidecar 记录与更新、无 sidecar 拒绝、未找到报错、`update_all` 跳过手动安装与部分失败继续） | 10 | `tests/skill_and_mgr.rs` + `tests/corruption_state.rs` | sidecar 遵循 §5.1（含 `resolved_commit`、`updated_at`，保留原 `installed_at` 与 `--name` 覆盖；`sha256` 仅记录用户显式固定值） |
| `create_test.go`（全部 8 项：用户目录脚手架、可被 `skill::parse` 加载、拒绝已存在/空描述/非法名、`--into`/`--project`、部分失败回滚） | 8 | `tests/skill_and_mgr.rs` | 项目路径 `.arbitrate/skills`，`README.md` 适配 `arbitrate skill install`（D18） |
| `writeproject_test.go`（全部 5 项：仅写 `SKILL.md` 无 sidecar、拒非法 MD/已存在目录/名不匹配、失败零残留） | 5 | `tests/skill_and_mgr.rs` | 项目路径为 `.arbitrate/skills` |
| `draft_test.go`（全部 15 项：`WriteDraft`/`ListDrafts`/`ListAllDrafts`/`ReadDraft`/`DeleteDraft`/`StrengthenDraft`/`GCDrafts`、路径穿越拒绝、对 `skill::load` 不可见、缺 sidecar 降级、同 session 幂等） | 15 | `tests/skill_and_mgr.rs` | 时间戳使用 Unix `i64`（§1.2），`.distill.json` 带 `schema_version: 1`（§5.3） |

---

## r5 签收核对

- 按任务记录真实执行的红灯、修复后绿灯和三平台 CI 证据。行为覆盖表以本计划所列 Rust 测试及后续责任为验收依据。
- 场景 `#3` 核对记忆归档恢复和 soul 章节保留，`#4` 核对 File CAS 历史回放及持久恢复，`#6` 核对强一致与遥测容错，`#8` 记录 Plan 3 路径测试和 Plan 6 重新信任测试的各自结果。
- 实现 PR 将四个恢复意图的实际 JSON fixture 与 Schema 逐项核对，覆盖锁和失败重试，保留冻结资产、验证既有 M2.0 契约，并写明实际的实现 SHA 与对应 CI。
