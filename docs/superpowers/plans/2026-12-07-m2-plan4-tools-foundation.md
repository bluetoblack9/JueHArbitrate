# M2.2（上）权限策略与工具运行时底座执行计划（M2 Plan 4 / B1）

> **状态**：r17（2026-12-08）完成第十六轮系统级评审修订（统一 LSP `EntryState::Closing` 为单一批次结构 `Closing { batch_id, attempts }`，单客户端作为单元素批次，统一 `references()`/`shutdown()`/排干超时三处的批次等待与按 `batch_id` 幂等提交，并补齐双客户端重试一成一败仅保留失败者验收），待确认后实施。
> **基线**：`main @ b9b0e9d`（当前分支 `feat/m2-plan4-tools-foundation` 已含 `a6fadf0` 相对上游路径文档同步）。
> **上游静态参考**：`../workspaceB/openC/seek`（`whyiyhw/seek` `main` 分支，`cb27b90d2979f5f840526100b28ade586d034df9` 提交版本，详见 [UPSTREAM-REFERENCE.txt](../../../UPSTREAM-REFERENCE.txt)；只读核对，不编译/运行 Go）。

**Goal:** 在 `arbitrate-tools` 中完整交付 M2.2（上 · B1）的全部权限策略与工具运行时底座模块——`cancel`（轻量协作取消信号）、`permission`、`askuser`、`registry`、`repeatguard`、`sandbox`、`bgjob`、`fsobserve` 与 `lspclient`，同时 100% 保持 M2.0 既有 `callbacks` / `spawner` 跨层契约兼容，覆盖 [docs/m2-test-matrix.md](../../m2-test-matrix.md) `#9` 中 B1 负责的双轴策略全组合矩阵、`ApprovalCallback` 与单调收紧（`#9` 其余的 `bash`/`git` 零子进程、`mcpconfig`/`hooksconfig` 信任门控与 `Agent` `ToolExecEnd` 映射按既定分工由 Plan 5 与 Plan 6 承接），为串行后续的 Plan 5（24 静态工具 + MCP）与 Plan 6（`arbitrate-agent`）提供稳定、可测试、三平台安全的底座。

**Architecture:** 全部实现落于 `crates/arbitrate-tools/src/`。跨层回调复用 M2.0 已冻结的 `arbitrate_tools::callbacks::{ToolSpec, ApprovalCallback, ApprovalRequest, ApprovalDecision, AskUserCallback, AskQuestion, QuestionOption, AskAnswer, Snapshotter, CostSink}` 与 `arbitrate_tools::spawner::*`，不反向依赖 `agent`/`tui`/`surfaces`/`llm`。全层统一使用 `ExecContext { policy: Arc<Policy>, cancel: Option<CancelSignal> }` 将会话策略与协作取消信号一并绑定到调度器与每个受委托工具执行端，消除策略分裂与绕过入口；`Registry` 仅暴露元数据查询 `meta()`（不暴露可执行 `Arc<dyn Tool>`）。按 [DECISIONS.md](../../DECISIONS.md) 落地安全与并发强化（D11 强制受控派发、`PlanAnalyze` 最终参数核查及 `Skill`/`memory_recall` 分析态零写盘；D13 三平台沙箱显式 `Capabilities{fs_write, network_deny}` 与 Linux Landlock ABI ≥ V3 + `allow_network=false` 双层 fail-closed；D03/D18 前缀缓存键序冻结与 UTF-8 字符边界安全截断），并同步修正总纲 §B1/§B2/§M2.4 D1 契约。

**Tech Stack:** Rust `1.90.0`（`rust-toolchain.toml`）· edition `2024` · `arbitrate-core`（`childenv` / `paths`）· `arbitrate-state`（M2.0 既有 `checkpoint` 契约）· `tokio` · `serde` / `serde_json`（禁 `preserve_order`）· `regex`（含 `regex::bytes::Regex`）· `base64` · Linux `landlock 0.4.8` · Unix `libc 0.2.191`（workspace 已锁定，零新增外部 crate）· Windows 原生 `kernel32`/`ntdll` FFI（`NtCreateFile(RootDirectory)` 逐段无跟随打开/创建、`GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`、`GetFileInformationByHandle`、`GetFinalPathNameByHandleW`、`CreateProcessW(EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED)` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` + Job Object + `QueryInformationJobObject` + `CancelIoEx`，零新依赖）。

---

## Global Constraints

- **工具链与锁定构建**：固定 Rust `1.90.0`（edition `2024`）。常规检查、构建、Clippy 和测试均带 `--locked`；**注意 Rust 1.90.0 尚未稳定 `str::floor_char_boundary`**（1.91 稳定），统一使用内部 4 行 UTF-8 字符边界辅助函数实现安全截断，严禁字节切片劈裂多字节字符。
- **依赖边界与最小变更（D02 / D05）**：
  - `arbitrate-tools` 仅允许依赖 workspace 内的 `arbitrate-core`、`arbitrate-state`、`arbitrate-deepseek`，严禁依赖 `arbitrate-llm`/`arbitrate-agent`/`arbitrate-tui`/`arbitrate-surfaces`。
  - Task 1 起即在 `crates/arbitrate-tools/Cargo.toml` 的 `[target.'cfg(unix)'.dependencies]` 声明 workspace 已锁定的 `libc = "0.2.191"`（供 Task 1 `openat`/`fstatat`/`fdopendir`/`O_NOFOLLOW`、Task 5 `waitid`/`killpg` 共用）；使用 `cargo check -p arbitrate-tools --offline` 同步 `Cargo.lock` 后，**立即校验 `git diff Cargo.lock` 仅在 `arbitrate-tools` 成员下新增 `"libc"` 边（零新外部包、零版本变动）**，随后恢复全量 `--locked`。Windows 原生调用全部采用隔离的 `#[cfg(windows)]` `#[link(name = "kernel32")]`/`#[link(name = "ntdll")] extern "system"` 绑定。
  - `tests/dependency_graph.rs` 默认与 `--all-features` 双门禁必须全绿，workspace 严禁开启 `serde_json/preserve_order`（D03）。
- **错误、Trait 与 Clippy 卫生约束**：
  - Task 1–7 全部公开错误枚举均实现 `fmt::Display + std::error::Error`（`ToolError` 同时实现 `Error::source()` 与 `From<PermissionError>`）；
  - 所有无参 `new()` 类型（`Registry`、`RepeatGuard`、`bgjob::Manager`、`fsobserve::Store`、`CallOptions`）同时实现 `Default`（满足 `-D warnings` 下的 `clippy::new_without_default`）；
  - 所有有状态策略/管理器类型均实现 `fmt::Debug`。
- **M2.0 既有契约零破坏**：`crates/arbitrate-tools/src/callbacks.rs`、`crates/arbitrate-tools/src/spawner.rs` 保持现有公开类型与 trait 签名不变，`crates/arbitrate-tools/tests/contracts.rs` 零修改通过。
- **冻结资产零触碰（D18）**：严禁修改 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`、`assets/builtin-skills/*`；用户可见提示与错误文案中的产品名/命令名最小适配为 `arbitrate`（如 `re-run arbitrate with --yolo`、`arbitrate sandbox:`、`clientInfo.name = "arbitrate"`），冻结协议前缀 `permission denied`、`[repeat-guard]` 及 `SEEK_*` 环境变量名原样保留。
- **每任务 TDD 验证顺序**：每任务先写失败的行为测试并确认因行为缺失而失败，再完成实现使测试转绿；每任务提交前运行 `cargo fmt --check --all` 与受影响测试（`-- -q`），Task 7 合并前运行完整本地门禁（`fmt` / `clippy --workspace --locked -- -D warnings` / `clippy -p arbitrate-tools --all-targets` / `cargo test --workspace --locked -- -q` / `dependency_graph` 双门禁 / Windows GNU 目标交叉检查）并等待三平台原生 CI 全绿。
- **权威文档同步回写（AGENTS.md）**：Task 7 在同一 PR 内同步更新 [docs/plans/m2-headless-agent.md](../../plans/m2-headless-agent.md) §B1（L155 `Action.Display` 校验与逐段句柄锚定的 `PreparedTarget` + `open_read_or_list_dir_verified`、L158 `bgjob` Unix 进程组清理边界说明、L159 `fsobserve` O(1) stat-only + 句柄 token + 三平台文件身份保证表、L160 `lspclient::Manager` 按 `lang.id` 缓存 + LSP 3.17 每 URI 串行 `didClose`/`didOpen` 与超时断连排干）、§B2（L185 `Skill` 在 `PlanAnalyze` 下跳过 `.stats.jsonl` 遥测写入）及 §M2.4 D1（明确 Linux Landlock trampoline 产品二进制 `arbitrate` 端到端验收交接），并在三平台 CI 通过后按流程更新 [docs/MIGRATION.md](../../MIGRATION.md) §3 与编写归档 `docs/archive/m2-plan4-tools-foundation/README.md`。

---

## 上游静态审计核实与有意偏差登记

| 模块 | 上游 Go 实际行为（`cb27b90`） | Plan 4 Rust 映射 / 有意强化偏差 | 依据 |
|---|---|---|---|
| `cancel` + `ExecContext` | Go 各处透传 `context.Context`，工具各自持有 `*permission.Policy` | 新增零依赖 `cancel::{CancelSource, CancelSignal}`（基于 `tokio::sync::watch<bool>`），并由 **`ExecContext { policy: Arc<Policy>, cancel: Option<CancelSignal> }`** 统一把会话级 `Policy` 与取消信号绑定并贯通到 `Registry::{dispatch, dispatch_stream}` 与工具 `execute`/`execute_stream` | P1-2 / Plan 5 & Plan 6 策略单一事实源 |
| `permission`（目录对象句柄锚定、按平台 `tail` 普通段约束、Unix `O_NONBLOCK` 防 FIFO 挂起、目录浅列表） | 上游 `read`/`write`/`edit` 用原始路径 `Check`、词法 `Resolve` 做 I/O，在边界检查与打开/创建之间存在目录/链接替换 TOCTOU；上游 `read` 支持目录浅列表 | **`Policy::prepare_path` 在单次逐段句柄步进期间直接产出锚定目录句柄，并明确目录对象授权模型**：① **Unix**：从 `/` 逐段 `openat(O_RDONLY \| O_DIRECTORY \| O_NOFOLLOW \| O_CLOEXEC)` 步进；遇到 `ELOOP` 或 `ENOTDIR`（macOS/BSD 对目录符号链接返 `ENOTDIR`）一律先 `fstatat(cur_fd, seg, AT_SYMLINK_NOFOLLOW)` 辨别 `S_ISLNK`（`readlinkat` ≤ 40 层）与普通非目录，停在最深已存在目录即持有当前 `OwnedFd`；② **Windows**：逐段 `ntdll::NtCreateFile(RootDirectory = cur_handle, single_segment, FILE_OPEN, FILE_OPEN_REPARSE_POINT)` 步进并持有 `anchor_dir_handle: OwnedHandle`，新建目录/文件直接在该父句柄下 `FILE_CREATE`；③ **按目标平台的 `tail` 强不变量（防未解析 `..` 逃逸且不误拒 Unix 合法文件名）**：遇到首个不存在段后收集 `tail` 时，`prepare_path` 与全部 `open_*_verified` 入口双层校验 `tail` 仅含平台合法的单一普通段——两平台均拒绝空段、`.`、`..` 与 `\0`；**Unix 拒绝 `'/'` 并允许文件名内合法的 `'\\'`**；**Windows 拒绝 `'/'`、`'\\'` 及非 `Component::Normal`（盘符/前缀）**；遇到如 `missing/../../outside/pwn.txt` 直接 fail-closed 拒绝且全程零 `mkdirat`/零写入；④ **目录对象授权语义与移出预检**：授权绑定于检查当下位于工作区内的该目录对象；对 `within_cwd == true` 目标，写入/新建前复核句柄当前路径（macOS `F_GETPATH` / Linux `/proc/self/fd` / Windows `GetFinalPathNameByHandleW`），已移出即拒（并诚实说明预检后并发 `rename` 属 OS 非原子边界）；⑤ **Unix `O_NONBLOCK` 防 FIFO 阻塞**：`open_read_verified`、`open_read_or_list_dir_verified` 与 `open_write_existing_verified` 首次打开末级均带 `O_NONBLOCK`，再经同一已打开 fd 执行 `fstat` 拒 FIFO/socket/device，确认普通文件后再清 `O_NONBLOCK`；`open_read_or_list_dir_verified` 在已验证目录句柄上枚举浅层项 | P2-2 / D11 / 上游 `edit.go:169-182`, `read.go:134-162,312-352` |
| `permission` + `registry`（不可绕过受控派发 + `Skill` 遥测） | 上游 `Lookup` 暴露可执行 `Tool`；`PlanAnalyze` 拒绝分散在各工具；`Skill` 成功调用写遥测 | 移除 `Registry::lookup`，仅暴露只读 `Registry::meta(&str) -> Option<ToolMeta>`；`Registry::{dispatch, dispatch_stream}` 强制收 `&ExecContext` 并把同一 `Arc<Policy>` 透传给执行端；`Tool::plan_analyze_check(&self, final_raw_args)` 审查 hooks 改写后最终参数（默认 fail-closed `Deny`）；明确 **`Skill` 在 `PlanAnalyze` 下允许返回技能正文但须跳过 `.stats.jsonl` 遥测写入** | P1-2 / D11 / §B2 Skill 契约 |
| `askuser` | `Question` 无 `id`；`AskBatch` 优先 `askBatchFn` 降级循环 `askFn`；`Answer` 互斥仅文档约定 | 复导出 `callbacks::{AskQuestion, QuestionOption, AskAnswer}`，`AskQuestion.id` 允许为空；支持批量/单问双回调槽双向降级；单问循环报错即返 `CallbackFailed`；导出 `validate_answer` 校验 3 选 1 互斥 | M2.0 `callbacks.rs` 对齐 / Plan 5 兼容 |
| `sandbox` | Linux 仅查 `abi >= 1` 且静默忽略 `AllowNetwork: false`；无 `Capabilities`；macOS 未带 `--` | 显式 `Capabilities { fs_write, network_deny }`；`argv` 拒空 `writable_dirs` 项；macOS 用 `/usr/bin/sandbox-exec --`、拒控制字符（`< 0x20 \|\| == 0x7F`）、同真实回环监听端口做 `allow_network=true` 成功 vs `false` 失败双对照；Linux `landlock 0.4` `ABI::V3` + `HardRequirement` + `FullyEnforced` + `args_os()` + `allow_network=false` 双层 fail-closed；明确 M2.4 D1 产品二进制 `arbitrate` 端到端交接 | P2-4 / D13 / D18 |
| `bgjob`（单所有者终止+reap、全生命周期托管 `ForegroundJob` 含 8 KiB 头部保留、`SpawnError`、保留读任务句柄） | `internal/bgjob` 进程无关；进程组终止在 `tools/bash` | ① **前后台全生命周期均持续登记在 `Manager` 中直至确认退出 + 前台头尾保留**：后台 `launch_process` 登记入 `state.jobs`（受 `max_jobs` 约束）；Plan 5 前台 `bash` 统一走 `Manager::spawn_foreground(cmd, spec) -> Result<ForegroundJob, BgJobError>`（登记入 `state.foreground`，不占后台 `max_jobs` 槽位，全程由 `process_owner_task` 跟踪直至确认清理完成），且**前台作业从首字节起同步保留永不覆盖的 `head` 缓冲（默认 `DEFAULT_FOREGROUND_HEAD_CAP = 8 KiB`）+ `64 KiB` 尾部环形缓冲 + `total_bytes`，经 `ForegroundJob::head_tail_snapshot()` 暴露给 Plan 5 兑现 8 KiB 头部+尾部截断契约**；`Manager::shutdown().await` 对 `state.jobs` 与 `state.foreground` 一视同仁终止并等待清理完成，返回包含全部未清理前/后台作业的 `Vec<(String, BgJobError)>`；② **`ProcessTree::spawn` 结构化 `SpawnError`**：Windows 回滚确认退出才返 `uncleaned: None`，回滚失败/超时返 `uncleaned: Some(tree)` 保留唯一 `hProcess`/`hJob` 移交单所有者置 `CleanupFailed`；③ **不可逆 `UnixTreePhase` + 保留读任务句柄**：`Status::occupies_slot()` 覆盖 `Running \| Terminating \| CleanupFailed`，仅进程与全部读任务均确认退出才释放槽位；④ 保留手动 `launch`/`set_killer` 兼容上游单测，`watch<u64>`、`regex::bytes::Regex`、`Err(BgJobError::Cancelled(..))` | P2-1 / 上游 `bash.go:41-102` / Microsoft I/O 取消与 Job Objects 规范 |
| `fsobserve`（句柄绑定 O(1) + 跨平台文件身份） | 源码实测为 **O(1) stat-only**（Unix `(dev, ino)`，非 Unix `(0, 0)`）；`Observe(path)` 读后按路径重 `stat` | 新增 `Token::from_file(&fs::File)`、`observe_token`、`note_elided_token`、`Decision::matches_file`：**Unix** 从 `MetadataExt::{dev, ino}` 取身份；**Windows** 从 `GetFileInformationByHandle` 取 `(dwVolumeSerialNumber, nFileIndex)`（NTFS 同长度同 mtime 替换可检出；仅 `Metadata` 无句柄或 FAT 卷降级为 `(size, mtime)` 明确写入 §B1 与覆盖表）；根治读后登记前替换误登记 | P1-4 / P2-1 / 上游 `fsobserve.go` |
| `lspclient`（零取消点创建登记、统一批次 `Closing { batch_id, attempts }` 门禁、`shutdown()` 优雅退出后重读复用批次） | 按 `lang.id` 缓存；无队列上限；重复 `didOpen` 无 `didClose`；`pathToURI` 仅拼 `"file://"` | ① **`CallOptions { timeout, cancel }`** 分离调用超时与取消；② **冷启动执行/回收隔离 + 同步零取消点创建登记 + 轮次化可重试 `begin_close()`**：`tracked_clients` 使用同步 `std::sync::Mutex<TrackedClients>` + 同步 `LaunchHandle::spawn_server(&cfg)` 零 `.await` 取消点；`Client::begin_close(&self) -> CloseAttempt { round, rx }`（纯同步无 `.await`）维护 `ReapState::{Open, Closing{round, rx}, Closed, CloseFailed{last_err}}`，每开启新一轮独立 `reaper_task` 递增 `round`；③ **统一批次结构 `EntryState::Closing { batch_id, attempts }`（其中每项为 `ClosingAttempt { client, round, attempt_rx }`，单客户端即单元素批次）与全入口单一不变量**：排干超时、`references()`、`shutdown()` 任一路径将 `Ready(client)` 或 `CleanupFailed { clients, .. }` 切入 `Closing` 时，均在 `Manager` 锁内分配单调 `batch_id`、为本批客户端同步调用 `begin_close()` 并写入 `Closing { batch_id, attempts }`；所有并发等待者（含同语言不同 URI 查询与 `shutdown()`）看到 `Closing` 绝不再调 `begin_close()`，共同 `await` 本批全部 `attempt_rx` 并按 `cur.batch_id == batch_id` 幂等提交（全部 `Ok(())` 移除条目允许冷启动；部分或全部失败则**仅将失败客户端保留在 `EntryState::CleanupFailed`**，已成功客户端剔除）；**`Manager::shutdown(&self) -> Vec<(String, LspError)>` 先看到 `Ready` 并在锁外执行 `2s` 优雅退出等待后，必须重新加锁读取 `state.entries[lang_id]`——若期间已被切入 `Closing { batch_id, attempts }` 则直接复用该批次绝不偷跑第 2 轮，仅仍为 `Ready` 时才在锁内开启单元素批次**；仍失败条目保留于 `state.unreaped` 交还调用方重试；④ **CAS+RAII 原子字节预算**（`64` 帧 / `16 MiB`）、每 URI 串行 + 排干超时断连 + 已排队查询重选、全 UTF-8 `%HH` URI、Windows `PATHEXT`、§B1 同步 | P2 / LSP 3.17 规范 |
| `registry` + `repeatguard` | Go 用 4 个组合 wrapper、`Add` 重名 panic、`truncateArgs` 按字节切 | 单装饰器透传全部属性含 `plan_analyze_check`（`execute_stream` 委派 `inner.execute_stream` 防双计数）；`register` 一次解析并缓存 `Value::Object` schema；`ToolError` 含 `Error::source()`、`From<PermissionError>`、三谓词穿透 `WithNote` 且保留 `permission denied:` 前缀；`unmarshal_strict` 前置守卫 `{`；UTF-8 字符边界安全截断 | D03 / `m2-headless-agent.md` §4 |

---

## 文件改动总览

| 任务 | 新建 / 修改路径 | 职责边界 |
|---|---|---|
| Task 1 | Create: `crates/arbitrate-tools/src/cancel.rs`, `crates/arbitrate-tools/src/permission.rs`, `crates/arbitrate-tools/tests/permission.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs`, `crates/arbitrate-tools/Cargo.toml`, `Cargo.lock` | `CancelSource`/`CancelSignal` + 绑定 `Arc<Policy>` 的 `ExecContext`；双轴权限策略、逐段句柄步进锚定的 `PreparedTarget`（`tail` 纯普通段约束防未解析 `..` 逃逸；Unix `openat`+`fstatat(AT_SYMLINK_NOFOLLOW)` 兼容 macOS 目录链接 `ENOTDIR` 且 `O_NONBLOCK` 防 FIFO 阻塞；Windows `NtCreateFile(RootDirectory)`；目录对象授权语义与写前句柄路径移出预检；`open_read_verified`/`open_read_or_list_dir_verified`/`open_create_new_verified`/`open_write_existing_verified` + `approve_prepared_path`）、`always_allow`、`pre_approved`、`generation`+`cwd` 复核、`on_destructive`、`reanchor`/`spawn`/`tighten`；同步 `libc 0.2.191` Unix 边 |
| Task 2 | Create: `crates/arbitrate-tools/src/askuser.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs` | `Mode(Ask/Disabled)`、`Batch`、复导出 `callbacks::{AskQuestion, QuestionOption, AskAnswer}`、单问/批量双回调槽与双向降级、中途取消早停、短/长返回防御性填充截断、`validate_question`/`validate_batch`/`validate_answer` |
| Task 3 | Create: `crates/arbitrate-tools/src/registry.rs`, `crates/arbitrate-tools/src/repeatguard.rs`, `crates/arbitrate-tools/tests/registry_repeatguard.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs` | `Tool` trait（含 `&ExecContext` 与 `plan_analyze_check`）、`ToolMeta`（移除 `lookup` 绕过口）、`ToolError`、唯一受控派发 `Registry::{dispatch, dispatch_stream}`、`wire()`、`whitelist`、`unmarshal_strict`/`missing_field`/UTF-8 安全截断、`canonical_args`、`RepeatGuard`、明确 `Skill` 分析态跳过遥测 |
| Task 4 | Create: `crates/arbitrate-tools/src/sandbox.rs`, `crates/arbitrate-tools/src/sandbox/{macos,linux,other}.rs`, `crates/arbitrate-tools/tests/sandbox_trampoline.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs`, `crates/arbitrate-tools/Cargo.toml` | 三平台能力矩阵 `Capabilities{fs_write, network_deny}`、macOS `/usr/bin/sandbox-exec --` + 同活回环端口联网/禁网双对照实测、Linux Landlock ABI ≥ V3 `HardRequirement` + `args_os()` re-exec trampoline + `allow_network=false` 双层 fail-closed、Windows/其他 no-op、明确 M2.4 D1 产品二进制交接 |
| Task 5 | Create: `crates/arbitrate-tools/src/bgjob.rs`, `crates/arbitrate-tools/src/bgjob/{ring,proc_unix,proc_windows,proc_other}.rs`, `crates/arbitrate-tools/tests/bgjob.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs` | 64 KiB 环形缓冲、启动交错挂起 + 单所有者 `process_owner_task` 统一终止/reap 状态机（`CleanupFailed` 仍占槽位；超时收尾保留可观察读任务句柄，仅进程与读任务均已清理才释放槽位；自然退出提前 EOF 与超时双分支均必清理）、Unix 不可逆 `UnixTreePhase`（reap 后重试永久禁发 `SIGKILL`，仅只读 `killpg(pgid, 0) == ESRCH` 观察并明示 POSIX 边界）、Windows `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` + `CREATE_SUSPENDED` 入 Job + 先终结 Job 再收管道 + 500ms 有界失败返回 |
| Task 6 | Create: `crates/arbitrate-tools/src/fsobserve.rs`, `crates/arbitrate-tools/tests/fsobserve.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs` | O(1) 防盲写观测存储、句柄绑定 `Token::from_file`（Unix `(dev, ino)` + Windows `GetFileInformationByHandle` `(volume_serial, file_index)` + 元数据降级说明）、`observe_token`/`note_elided_token`/`Decision::matches_file`、读后登记前替换回归 |
| Task 7 | Create: `crates/arbitrate-tools/src/lspclient.rs`, `crates/arbitrate-tools/src/lspclient/{framing,types,client,manager}.rs`, `crates/arbitrate-tools/tests/lspclient.rs`<br>Modify: `crates/arbitrate-tools/src/lib.rs`, `docs/plans/m2-headless-agent.md` (§B1 + §B2 + §M2.4 D1)<br>Acceptance: `docs/MIGRATION.md`, `docs/archive/m2-plan4-tools-foundation/README.md` | 有界 `Content-Length` framing、CAS+RAII 原子字节预算有界发送队列（64 帧 / 16 MiB）无死锁 `Client`（`CallOptions` + `did_close` + 每 URI 串行与排干超时主动断连 + 已排队查询凭 `ClosedBeforeSend` 在原取消/截止时间下重选连接）、`LaunchHandle::spawn_server` 同步 `std::sync::Mutex` 零取消点创建登记 + `launch_task`/`coordinator_task` 分离的冷启动回收与同语言重试、同步 §B1/§B2/§D1 文档、全量本地与三平台 CI 验收及归档 |

---

### Task 1: 协作取消原语、共享执行上下文与锚定句柄两阶段权限策略（`arbitrate-tools::{cancel, permission}`）

**Files:**
- Create: `crates/arbitrate-tools/src/cancel.rs`
- Create: `crates/arbitrate-tools/src/permission.rs`
- Create: `crates/arbitrate-tools/tests/permission.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`
- Modify: `crates/arbitrate-tools/Cargo.toml`（添加 `[target.'cfg(unix)'.dependencies] libc = "0.2.191"`）
- Modify: `Cargo.lock`（经 `cargo check -p arbitrate-tools --offline` 仅同步 `arbitrate-tools` 对已有 `libc 0.2.191` 的边）

**Interfaces:**
- Consumes: `tokio::sync::watch`, `crate::callbacks::{ApprovalCallback, ApprovalDecision, ApprovalRequest}`, Unix `libc 0.2.191`, Windows `kernel32`/`ntdll` (`NtCreateFile`, `GetFileInformationByHandle`, `GetFileInformationByHandleEx`, `GetFinalPathNameByHandleW`)
- Produces (`pub mod cancel`, `pub mod permission`):
  ```rust
  // cancel.rs
  #[derive(Debug)]
  pub struct CancelSource { /* watch::Sender<bool> */ }
  #[derive(Debug, Clone)]
  pub struct CancelSignal { /* watch::Receiver<bool> */ }
  impl CancelSource {
      pub fn new() -> (Self, CancelSignal);
      pub fn cancel(&self);
      pub fn is_cancelled(&self) -> bool;
      pub fn signal(&self) -> CancelSignal;
  }
  impl CancelSignal {
      pub fn is_cancelled(&self) -> bool;
      pub async fn cancelled(&self);
  }

  /// 调度层与受委托工具共用的会话执行上下文（绑定同一会话 `Arc<Policy>` 与可选取消信号）。
  #[derive(Debug, Clone)]
  pub struct ExecContext {
      policy: Arc<crate::permission::Policy>,
      cancel: Option<CancelSignal>,
  }
  impl ExecContext {
      pub fn new(policy: Arc<crate::permission::Policy>) -> Self;
      pub fn with_cancel(policy: Arc<crate::permission::Policy>, cancel: CancelSignal) -> Self;
      pub fn policy(&self) -> &Arc<crate::permission::Policy>;
      pub fn workflow(&self) -> crate::permission::Workflow;
      pub fn cancel(&self) -> Option<&CancelSignal>;
      pub fn is_cancelled(&self) -> bool;
  }

  // permission.rs
  pub const ERR_DENIED_PREFIX: &str = "permission denied";

  #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
  pub enum Kind {
      Bash,
      Write,
      Edit,
      Read,
      MemoryRemember,
      SkillInstall,
      Git,
  }
  impl Kind {
      /// "bash" | "write" | "edit" | "read" | "memory_remember" | "skill_install" | "git"
      pub fn as_str(&self) -> &'static str;
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
  pub enum Preference { Deny = 0, Ask = 1, Yolo = 2 }
  impl Preference { pub fn as_str(&self) -> &'static str; }

  #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
  pub enum Workflow { None = 0, PlanAnalyze = 1, PlanExecute = 2 }
  impl Workflow { pub fn as_str(&self) -> &'static str; }

  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct Display {
      pub diff: Option<String>,
      pub memory_name: Option<String>,
      pub memory_tagline: Option<String>,
      pub skill_name: Option<String>,
      pub skill_source: Option<String>,
      pub skill_target: Option<String>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct Action {
      pub kind: Kind,
      pub path: Option<PathBuf>,
      pub command: Option<String>,
      pub read_only: bool,
      pub display: Display,
  }
  impl Action { pub fn to_approval_request(&self) -> ApprovalRequest; }

  /// 跨平台句柄级文件身份（用于将首次打开、diff 预读与写前复核绑定到同一文件版本）。
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub struct FileIdentity {
      pub dev: u64,
      pub ino: u64,
      pub size: u64,
      pub modified: Option<std::time::SystemTime>,
  }
  impl FileIdentity {
      pub fn from_file(file: &std::fs::File) -> std::io::Result<Self>;
      pub fn matches(&self, other: &Self) -> bool; // 任一侧 modified == None 时 fail-closed 返回 false
  }

  /// 基于已验证目录句柄枚举的单条浅层目录项（供 Plan 5 `read` 目录浅列表复用，零路径二次解析）。
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct VerifiedDirEntry {
      pub name: String,
      pub is_dir: bool,
      pub size: u64,
  }

  /// `PreparedTarget::open_read_or_list_dir_verified` 的统一安全只读结果。
  #[derive(Debug)]
  pub enum VerifiedRead {
      File { file: std::fs::File, identity: FileIdentity },
      Dir { entries: Vec<VerifiedDirEntry> },
  }

  /// Phase 1 锚定目标：在 `prepare_path` 逐段步进解析当下即持有最深已存在锚定目录的内核句柄
  ///（Unix: 逐段 `openat(O_NOFOLLOW)` 走出的 `OwnedFd`，绝不按完整路径二次 `open`；
  /// Windows: 逐段 `NtCreateFile(RootDirectory, FILE_OPEN_REPARSE_POINT)` 走出的 `OwnedHandle`）
  /// 及剩余相对子段，彻底封闭解析期与创建前的目录/链接替换 TOCTOU。
  #[derive(Debug)]
  pub struct PreparedTarget {
      physical: PathBuf,
      phys_root: Option<PathBuf>,
      within_cwd: bool,
      cwd_snapshot: PathBuf,
      generation: u64,
      /// Unix: 逐段 `openat` 步进得到的锚定目录 `OwnedFd` + 剩余相对段
      /// Windows: 逐段 `NtCreateFile(RootDirectory)` 步进得到的锚定目录 `OwnedHandle` + 剩余相对段
      anchor: TargetAnchor,
  }
  impl PreparedTarget {
      pub fn physical(&self) -> &Path;
      pub fn within_cwd(&self) -> bool;
      /// 无竞态普通文件只读打开（供 `edit` Phase 1 预读等只接受普通文件的场景；先校验 `tail` 纯普通段）：
      /// Unix 从 `anchor_dir_fd` 逐级无跟随打开，末级带 `O_NONBLOCK` + 同句柄 `fstat` 拒 FIFO/非普通文件后清 `O_NONBLOCK`；
      /// Windows 从 `anchor_dir_handle` 逐级 `NtCreateFile(RootDirectory, FILE_OPEN, FILE_OPEN_REPARSE_POINT)` 打开普通文件。
      pub fn open_read_verified(&self) -> Result<(std::fs::File, FileIdentity), PermissionError>;
      /// 无竞态文件/目录统一只读入口（供 Plan 5 `read` 兼容上游目录浅列表行为；先校验 `tail` 纯普通段）：
      /// Unix 末级带 `O_NONBLOCK` 打开后以同一句柄 `fstat` 判别，普通文件清 `O_NONBLOCK` 返 `VerifiedRead::File`，
      /// 目录直接经 `fdopendir` + `fstatat(AT_SYMLINK_NOFOLLOW)`（Windows `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`）返回 `VerifiedRead::Dir`，FIFO/特殊文件立即拒绝不挂起。
      pub fn open_read_or_list_dir_verified(&self) -> Result<VerifiedRead, PermissionError>;
      /// 无竞态新建打开（供新建 `write`：先校验 `tail` 仅含单一普通段拒未解析 `..` 且全程零写入，对 `within_cwd` 目标先做句柄当前路径移出预检，再在已验证父句柄下逐段创建）：
      /// Unix 从 `anchor_dir_fd` 逐级 `mkdirat`+`openat(O_DIRECTORY|O_NOFOLLOW)` 建父目录，末级 `openat(O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW)`；
      /// Windows 从 `anchor_dir_handle` 逐级 `NtCreateFile(RootDirectory, single_segment, FILE_CREATE/FILE_OPEN, FILE_DIRECTORY_FILE|FILE_OPEN_REPARSE_POINT)` 建父目录，末级 `NtCreateFile(RootDirectory, leaf, FILE_CREATE, FILE_NON_DIRECTORY_FILE|FILE_OPEN_REPARSE_POINT)`。
      pub fn open_create_new_verified(&self) -> Result<std::fs::File, PermissionError>;
      /// 无竞态已有文件写打开（供 `edit`/覆盖 `write`；先校验 `tail` 纯普通段并跑移出预检）：
      /// 在锚定目录句柄内以无跟随方式打开已有普通文件（Unix 带 `O_NONBLOCK` 防 FIFO 挂起、不创建不截断），并核验句柄身份匹配 `expected` 后才返回给调用方截断写入。
      pub fn open_write_existing_verified(
          &self,
          expected: &FileIdentity,
      ) -> Result<std::fs::File, PermissionError>;
  }

  #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
  pub struct Restriction { pub pref: Option<Preference>, pub workflow: Option<Workflow> }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum PermissionError {
      Denied(String), // Display 恒为 "permission denied: {detail}"
      InvalidPolicy(String),
  }
  impl PermissionError {
      pub fn denied(detail: impl Into<String>) -> Self;
      pub fn is_denied(&self) -> bool;
  }

  pub type DestructiveHook = Arc<dyn Fn(&Action) + Send + Sync>;

  pub struct Policy { /* RwLock<PolicyState> + fmt::Debug */ }
  impl Policy {
      pub fn new(cwd: impl AsRef<Path>, pref: Preference) -> Result<Self, PermissionError>;
      pub fn reanchor(&self, cwd: impl AsRef<Path>) -> Result<(), PermissionError>;
      pub fn set_approval_callback(&self, cb: Option<Arc<dyn ApprovalCallback>>);
      pub fn set_on_destructive(&self, hook: Option<DestructiveHook>);
      pub fn pref(&self) -> Preference;
      pub fn set_pref(&self, pref: Preference);
      pub fn workflow(&self) -> Workflow;
      pub fn set_workflow(&self, workflow: Workflow);
      pub fn pre_approved(&self) -> bool;
      pub fn set_pre_approved(&self, approved: bool);
      pub fn set_always_allow(&self, kind: Kind);
      pub fn always_allowed(&self, kind: Kind) -> bool;
      pub fn cwd(&self) -> PathBuf;
      pub fn prepare_path(&self, raw_path: impl AsRef<Path>) -> Result<PreparedTarget, PermissionError>;
      pub async fn approve_prepared_path(
          &self,
          target: &PreparedTarget,
          action: &Action,
      ) -> Result<(), PermissionError>;
      pub async fn authorize_path(&self, action: &Action) -> Result<PreparedTarget, PermissionError>;
      pub fn resolve(&self, path: impl AsRef<Path>) -> Result<PathBuf, PermissionError>;
      pub fn is_yolo(&self) -> bool;
      pub fn is_plan(&self) -> bool;
      pub fn spawn(&self, cwd: impl AsRef<Path>, restriction: Restriction) -> Result<Self, PermissionError>;
      pub fn tighten(&self, restriction: Restriction) -> Result<Self, PermissionError>;
      pub async fn check(&self, action: &Action) -> Result<(), PermissionError>;
      pub fn is_destructive(action: &Action) -> bool;
  }
  ```

- [ ] **Step 1: 同步 `libc = "0.2.191"` Unix 边并先写失败测试（`crates/arbitrate-tools/tests/permission.rs`）**

在 `crates/arbitrate-tools/Cargo.toml` 添加 `[target.'cfg(unix)'.dependencies] libc = "0.2.191"`，执行 `cargo check -p arbitrate-tools --offline` 并核对 `git diff Cargo.lock` 仅增加 `arbitrate-tools` 对 `libc` 的边。随后编写覆盖 `Preference(3) × Workflow(3)` 矩阵、悬空符号链接拒绝、**含未解析 `..` 的新建路径（如 `missing/../../outside/pwn.txt`）被拒绝且全程零目录/零文件创建**、**Unix 真实无写端 FIFO（`mkfifo`）经三个打开入口立即拒绝不挂起**、工作区内合法目录符号链接成功打开与列目录（覆盖 macOS `openat(O_DIRECTORY|O_NOFOLLOW)` 返 `ENOTDIR` 场景）、经由符号链接/junction 越界建深层新文件时被拒且外部目标目录零文件/零目录创建、准备后目录对象本身被 `rename` 移出工作区时写前预检拒绝写入、`prepare_path` 后首次打开前替换全链拦截、`open_read_or_list_dir_verified` 安全目录浅列表，以及 `edit` 两阶段绑定回归的失败测试。运行 `cargo test -p arbitrate-tools --locked --test permission`，确认 FAIL。

- [ ] **Step 2: 实现 `crates/arbitrate-tools/src/cancel.rs`、`permission.rs` 并在 `lib.rs` 导出**

核心实现细节：
1. **`cancel.rs`**：`CancelSignal::cancelled()` 先 `borrow_and_update()` 再 `changed().await`，未取消 drop sender 不误触发；`ExecContext` 绑定共享 `Arc<Policy>` 与可选 `CancelSignal`。
2. **逐段句柄步进锚定的 `PreparedTarget`、`tail` 纯普通段约束、Unix `O_NONBLOCK` 防 FIFO 阻塞与目录浅列表入口（P1 / P2-1 核心修复）**：
   - `prepare_path(raw_path)`：
     - 读锁快照 `(cwd, generation)` 后释锁；归一化绝对/相对路径（Windows 归一化 `\??\UNC\`/`\??\`、根相对重置、盘符相对拒绝、前缀等价 `Disk`↔`VerbatimDisk` / `UNC`↔`VerbatimUNC` + ASCII 大小写折叠）；
     - **单次逐段句柄步进（彻底消除“先解析再按完整路径打开锚点”的时序缺口）**：
       - **Unix**：先定位规范化 `cwd` 并取得其目录 `(dev, ino)` 锚点；随后从根 `/` 以 `open("/", O_RDONLY | O_DIRECTORY | O_CLOEXEC)` 起步，**逐段 `openat(cur_fd, seg, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` 前向步进**：
         - **跨 Linux/macOS 正确区分目录符号链接与普通非目录**：当 `openat` 返回 **`ELOOP` 或 `ENOTDIR`**（Linux 遇符号链接返 `ELOOP`，**macOS/BSD 对指向现有目录的符号链接返 `ENOTDIR`**）时，**一律先调 `fstatat(cur_fd, seg, &st, AT_SYMLINK_NOFOLLOW)` 判别类型**：
           - `S_ISLNK(st.st_mode)` → 调 `readlinkat(cur_fd, seg)` 读取链接目标，累计跳转 ≤ 40 次并展开剩余段继续步进；
           - 非链接（如普通文件）→ 若为末级则保留当前父目录 `cur_fd` 为 `anchor_dir_fd` 且 `tail = [seg]`，若为中间段则返回 `ENOTDIR` 错误；
           - 若 `fstatat` 看到 `S_ISDIR`（极罕见并发替换）→ 在步进上限内重试该段 `openat`；
         - 遇到 `ENOENT` 则立即停在**当前握在手里的 `cur_fd`** 作为 `anchor_dir_fd` 并收集剩余段 `tail`；非 `ENOENT` 错误一律 fail-closed；步进过程中若某一已验证目录 fd 的 `fstat` 命中 `cwd` 目录的 `(dev, ino)` 且后续段未通过 `..` 或符号链接离开，则判定 `within_cwd = true`；全程绝不按完整路径二次 `open`！
       - **Windows**：先规范化 `phys_root`；随后打开卷根目录句柄（如 `\\?\C:\` 或 `\\?\UNC\server\share\`），**逐段调用 `ntdll::NtCreateFile(RootDirectory = cur_handle, ObjectName = seg, DesiredAccess = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE, CreateDisposition = FILE_OPEN, CreateOptions = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 前向步进**（检测到 `FILE_ATTRIBUTE_REPARSE_POINT` 则经 `FSCTL_GET_REPARSE_POINT` 解析目标、累计 ≤ 40 层重新步进；遇到 `STATUS_OBJECT_NAME_NOT_FOUND` 则保留**当前已打开的 `cur_handle: OwnedHandle`** 为 `anchor_dir_handle` 与 `tail`；末级为非目录文件则保留父目录 `cur_handle` 与 `tail = [leaf]`）；用 `GetFinalPathNameByHandleW(anchor_dir_handle)` 获取内核规范路径拼接 `tail` 得到 `physical` 并与 `phys_root` 做边界判定！
     - **按目标平台的 `tail` 纯普通段强不变量（P1 / P2-2 核心修复）**：
       - 对已存在的祖先目录，`..` 在上述逐段步进阶段即被真实解析；**一旦遇到首个不存在的段进入 `tail` 收集阶段，立即调用 `validate_tail_segments(&tail)` 按目标平台校验每一段均为合法单一普通名称**：
         - **两平台均拒绝**：空段、`.`、`..`、含 `\0`；
         - **`#[cfg(unix)]`**：拒绝包含 `'/'`（POSIX 路径分隔符），**允许文件名内合法的 `'\\'`**（如 `foo\bar.txt` 在 macOS/Linux 上可正常读取与新建）；
         - **`#[cfg(windows)]`**：拒绝包含 `'/'`、`'\\'` 以及非 `Component::Normal`（如盘符/前缀 `C:`、`\\?\`）；
       - 若剩余段出现未解析的 `..`（如 `missing/../../outside/pwn.txt`），`prepare_path` 直接 fail-closed 返回 `PermissionError::denied("unresolved parent directory segment '..' after missing component")`；
       - **纵深防线**：`open_create_new_verified` / `open_read_verified` / `open_read_or_list_dir_verified` / `open_write_existing_verified` 在执行任何 `mkdirat` / `openat` / `NtCreateFile` 之前均再次断言 `validate_tail_segments(&self.tail)`，确保未解析父目录段绝无法借相对句柄逃逸且**全程零目录创建、零文件写入**！
   - **明确目录对象授权语义与写前移出预检**：
     - **授权模型**：`PreparedTarget` 的句柄锚定遵循 **capability-based 目录对象授权**——`prepare_path` 证明检查当下该目录对象严格位于边界内，且后续所有经由原路径植入符号链接/junction 的替换攻击均被内核句柄彻底拦截（**经由符号链接/junction 越界零创建** 100% 成立，且 Windows 不存在先建后删副作用）。
     - **目录对象自身被 `rename` 移出工作区的纵深预检与 OS 边界**：对 `within_cwd == true` 的目标，在 `open_create_new_verified` 与 `open_write_existing_verified` 执行写/建操作前，额外查询已打开锚定句柄的当前内核路径（macOS `fcntl(fd, F_GETPATH)` / Linux `readlink("/proc/self/fd/{fd}")` / Windows `GetFinalPathNameByHandleW(handle)`）并复核其仍位于 `phys_root` 之内，若该目录对象在准备/审批后已被移出工作区则立即 fail-closed 拒绝；**同时诚实声明 OS 物理边界**：此预检拦截所有写前已发生的目录移出，但 OS 不提供“跨祖先目录并发 `rename` 原子的 `openat`/`NtCreateFile`”，预检之后、内核 syscall 执行瞬间的同权限并发 `rename` 仍按已授权的目录对象执行。
   - **`open_read_verified()`**（普通文件，供 `edit` 预读等；**Unix `O_NONBLOCK` 防 FIFO 挂起**）：
     - Unix：先校验 `tail` 纯普通段，从 `anchor_dir_fd` 逐段 `openat(O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` 走中间目录，末级以 **`openat(O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)`** 非阻塞打开（遇无写端 FIFO 立即返回不挂起！），对**同一已打开 fd** 执行 `fstat` 校验为普通文件（拒绝目录/FIFO/socket/device/符号链接），确认普通文件后用 `fcntl(F_GETFL)`/`fcntl(F_SETFL, flags & !O_NONBLOCK)` 清除 `O_NONBLOCK`，返回 `(File, FileIdentity::from_file(&file)?)`；
     - Windows：先校验 `tail` 纯普通段，从 `anchor_dir_handle` 逐段 `NtCreateFile(RootDirectory, seg, FILE_OPEN, FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 核验非 reparse point，末级 `NtCreateFile(RootDirectory, leaf, FILE_GENERIC_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 核验非 reparse point 并封装为 `File`，返回 `(File, FileIdentity::from_file(&file)?)`；
   - **`open_read_or_list_dir_verified()`**（统一安全只读，供 Plan 5 `read` 兼容上游目录浅列表；**Unix `O_NONBLOCK` 防 FIFO 挂起**）：
     - Unix：先校验 `tail` 纯普通段，从 `anchor_dir_fd` 以 **`openat(O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)`** 非阻塞无跟随打开末级，对**同一已打开 fd** 执行 `fstat`：若为普通文件则清除 `O_NONBLOCK` 返回 `VerifiedRead::File`；若为目录（含 `tail` 为空即直接 dup `anchor_dir_fd`）则用 `libc::fdopendir` + `readdir` 枚举子项，对每项经 `fstatat(dir_fd, name, AT_SYMLINK_NOFOLLOW)` 取 `is_dir`/`size`（不跟随符号链接、不重走路径），返回 `VerifiedRead::Dir { entries }`；FIFO/socket/device 等其他特殊文件立即关闭 fd 并拒绝（绝不挂起）；
     - Windows：先校验 `tail` 纯普通段，从 `anchor_dir_handle` 经 `NtCreateFile(RootDirectory, leaf, FILE_GENERIC_READ | FILE_LIST_DIRECTORY | SYNCHRONIZE, FILE_OPEN, FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 打开末级并核验非 reparse point（若 `tail` 为空则直接复用 `anchor_dir_handle` 副本）；普通文件返回 `VerifiedRead::File`；目录则直接对该已验证句柄调用 `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` 读取浅层项（零路径重解析）并返回 `VerifiedRead::Dir { entries }`；
   - **`open_create_new_verified()`**（新建 `write`，先校验 `tail` 纯普通段并跑 `within_cwd` 移出预检，再在已验证父句柄下逐段创建）：
     - Unix：从 `anchor_dir_fd` 逐级 `mkdirat(0o755)` + `openat(O_DIRECTORY | O_NOFOLLOW)` 创建/步进中间目录，末级 `openat(O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o644)`；
     - Windows：从 `anchor_dir_handle` 逐级以 `NtCreateFile(RootDirectory = cur_handle, ObjectName = seg, CreateDisposition = FILE_CREATE, CreateOptions = FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 创建缺失中间目录（遇 `STATUS_OBJECT_NAME_COLLISION` 则用 `FILE_OPEN` + `FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT` 打开并拒绝 `FILE_ATTRIBUTE_REPARSE_POINT`），末级以 `NtCreateFile(RootDirectory = cur_handle, ObjectName = leaf, DesiredAccess = FILE_GENERIC_WRITE | SYNCHRONIZE, CreateDisposition = FILE_CREATE, CreateOptions = FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 直接在已验证父句柄下新建（绝不先按路径建目录/文件再复核删除）；
   - **`open_write_existing_verified(expected)`**（`edit` / 覆盖 `write`，先校验 `tail` 纯普通段并跑 `within_cwd` 移出预检）：
     - Unix 同样以 **`O_WRONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`** 非阻塞打开已有文件（无 `O_CREAT`/无 `O_TRUNC`，遇 FIFO 立即失败或由 `fstat` 拒绝不挂起），校验 `fstat` 为普通文件后清除 `O_NONBLOCK`；Windows 以 `NtCreateFile(RootDirectory, leaf, FILE_GENERIC_WRITE | SYNCHRONIZE, FILE_OPEN, FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT)` 打开并核验非 reparse point；读取打开句柄的 `FileIdentity::from_file(&file)`，**仅当 `expected.matches(&current)` 为 `true` 才返回句柄**（否则立即报错拒绝覆写）；
   - **`approve_prepared_path(target, action)`**：校验 `state.cwd == target.cwd_snapshot`（两阶段间 `reanchor` 则 fail-closed），直接使用 `target.physical` 与 `target.within_cwd` 走完整裁决与 `ApprovalCallback` + `generation` 复核 + `on_destructive`。
3. **双轴裁决与 `spawn`/`tighten`**：严格保持 `ReadOnly` bash 短路 → `Workflow` 终结门禁 → `Preference`（`always_allow` 仅在 `PrefAsk` 跳过回调）→ 审批后 `generation`/`cwd` 复核 → `on_destructive`（`catch_unwind`）及单调收紧语义。

- [ ] **Step 3: 补齐 `crates/arbitrate-tools/tests/permission.rs`**

覆盖：53 项上游行为 + 悬空符号链接拒绝 + 含未解析 `..` 的新建路径（如 `missing/../../outside/pwn.txt`）被拒绝且全程零目录/零文件创建 + **Unix 工作区内含反斜杠的合法文件名（如 `foo\bar.txt`）经 `prepare_path` + `open_create_new_verified`/`open_read_verified` 均成功（不误拒平台合法文件名）** + Unix 真实无写端 FIFO（`mkfifo`）经 `open_read_verified`/`open_read_or_list_dir_verified`/`open_write_existing_verified` 瞬间拒绝不挂起 + 工作区内合法目录符号链接（`dir_link -> real_dir`）打开文件与目录浅列表成功（覆盖 macOS `ENOTDIR` 分支） + 合成目录 `link/../target.txt` 一致打开 + 经由符号链接/junction 越界零创建断言 + 目录对象被 `rename` 移出工作区时写前句柄路径复核拒绝写入 + 首次打开前替换三入口拦截 + `open_read_or_list_dir_verified` 安全目录浅列表（含目录被替换为外指符号链接拦截） + `edit` 两阶段完整闭环（含中途 `reanchor` 与审批后文件替换拦截） + `..foo` + `on_destructive` panic 恢复。

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --test permission -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 1**

```sh
git add Cargo.lock crates/arbitrate-tools/Cargo.toml crates/arbitrate-tools/src/lib.rs crates/arbitrate-tools/src/cancel.rs crates/arbitrate-tools/src/permission.rs crates/arbitrate-tools/tests/permission.rs
git commit -m "feat(tools): 实现协作取消、共享执行上下文与锚定句柄两阶段权限策略"
```

---

### Task 2: 向用户提问策略与单问/批量校验（`arbitrate-tools::askuser`）

**Files:**
- Create: `crates/arbitrate-tools/src/askuser.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`

**Interfaces:**
- Consumes & Re-exports: `pub use crate::callbacks::{AskAnswer, AskQuestion, AskUserCallback, QuestionOption};`
- Produces (`pub mod askuser`): `Mode`, `Batch`, `AskUserError`, `SingleAskCallback`, `Policy::{new, mode, set_mode, set_batch_callback, set_single_callback, ask, ask_batch}`, `validate_question`, `validate_batch`, `validate_answer`。

- [ ] **Step 1: 先写失败单测（`askuser::tests`）**

覆盖 `validate_question`（空 `prompt`、2..=4 选项、重复 ID、保留 `"other"`、空 label、允许空 `AskQuestion.id`）、`validate_batch`（1..=4 问、0-based `question 1` 索引）、`validate_answer`（三态精确互斥 + 拒全空与空项）与 `Policy::{ask, ask_batch}`。运行 `cargo test -p arbitrate-tools --locked --lib askuser`，确认 FAIL。

- [ ] **Step 2: 实现 `crates/arbitrate-tools/src/askuser.rs` 并在 `lib.rs` 导出**

锁外 `.await`、双回调槽双向降级、中途取消早停并补齐 `cancelled: true`、单问回调遇 `Err` 立即返 `CallbackFailed`、短返回补齐/长返回截断。

- [ ] **Step 3: 补齐全部 23 项上游行为 + `validate_answer` + 并发 `ask`/`set_mode` 单测**

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --lib askuser -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 2**

```sh
git add crates/arbitrate-tools/src/lib.rs crates/arbitrate-tools/src/askuser.rs
git commit -m "feat(tools): 实现单问与批量 askuser 策略及结构校验"
```

---

### Task 3: 工具核心 Trait、受控派发注册表与重复调用守卫（`registry` + `repeatguard`）

**Files:**
- Create: `crates/arbitrate-tools/src/registry.rs`
- Create: `crates/arbitrate-tools/src/repeatguard.rs`
- Create: `crates/arbitrate-tools/tests/registry_repeatguard.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`

**Interfaces:**
- Consumes: `crate::callbacks::ToolSpec`, `crate::cancel::ExecContext`, `crate::permission::{PermissionError, Workflow}`, `serde`, `serde_json`
- Produces (`pub mod registry`, `pub mod repeatguard`):
  - `StreamDelta`、`StreamPush`、`ToolFuture`、`ToolMeta { name, description, is_read_only, supports_streaming }`、`PlanAnalyzeDecision::{Allow, DelegateToToolCheck, Deny { reason, hint }}`、`ToolError`（实现 `Display` + `Error::source()` + `From<PermissionError>` + `is_denied`/`is_cancelled`/`is_unknown_tool` 穿透 `WithNote`）、`RegistryError`、`Tool` trait（`execute(&self, ctx: &ExecContext, raw_args)`、`execute_stream`、`plan_analyze_check(&self, final_raw_args)` 默认 fail-closed `Deny`）；
  - `Registry`：私有持 `Arc<dyn Tool>`，对外仅暴露 `register`、`meta`（**不暴露可执行句柄**）、`contains`、`len`、`is_empty`、`wire`（`OnceLock` 缓存 `Value::Object` 排序冻结）、`whitelist<S: AsRef<str>>`、`names`、唯一受控派发 `dispatch(&self, ctx: &ExecContext, name, final_raw_args)` 与 `dispatch_stream(&self, ctx: &ExecContext, name, final_raw_args, push)`；
  - `assert_no_tool_streams_and_is_read_only`、`unmarshal_strict`（前置守卫首非空白 `{`）、`missing_field`、UTF-8 字符边界安全 `truncate_args`（200B + `"…"`）；
  - `canonical_args`、`RepeatGuard`（`[3, 5, 8]`、500B UTF-8 预览）、`with_repeat_guard`（单装饰器透传全部属性含 `plan_analyze_check`，`execute_stream` 委派 `inner.execute_stream` 且不推 `StreamDelta`）。

- [ ] **Step 1: 先写失败测试（`crates/arbitrate-tools/tests/registry_repeatguard.rs`）**

覆盖冻结排序、`meta()`、`whitelist`、严格反序列化、普通与流式 `PlanAnalyze` 拒绝（断言执行次数 == 0 且 0 次 `StreamDelta`）、共享 `ctx.policy()` 受委托工具校验 hooks 改写后参数、`Skill` 分析态跳过遥测写入，以及 `RepeatGuard`。运行确认 FAIL。

- [ ] **Step 2: 实现 `registry.rs` 与 `repeatguard.rs` 并在 `lib.rs` 导出**

`dispatch` / `dispatch_stream` 与工具执行端共用同一 `ctx.policy()`；明确 Plan 5 中 `memory_recall` 与 `Skill` 在 `ctx.workflow() == Workflow::PlanAnalyze` 时跳过一切磁盘写（`touch_recall`/晋升与 `.stats.jsonl` 遥测追加）。

- [ ] **Step 3: 补齐全部 42 项上游测试行为 + 共享策略与 `Skill` 分析态跳过遥测回归**

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --test registry_repeatguard -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 3**

```sh
git add crates/arbitrate-tools/src/lib.rs crates/arbitrate-tools/src/registry.rs crates/arbitrate-tools/src/repeatguard.rs crates/arbitrate-tools/tests/registry_repeatguard.rs
git commit -m "feat(tools): 实现受控派发注册表、策略绑定执行与重复调用守卫"
```

---

### Task 4: 三平台子进程沙箱能力矩阵与 Linux Landlock Trampoline（`arbitrate-tools::sandbox`）

**Files:**
- Create: `crates/arbitrate-tools/src/sandbox.rs`
- Create: `crates/arbitrate-tools/src/sandbox/{macos,linux,other}.rs`
- Create: `crates/arbitrate-tools/tests/sandbox_trampoline.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`, `crates/arbitrate-tools/Cargo.toml`（`[[test]] name = "sandbox_trampoline" harness = false`）

**Interfaces:**
- Produces (`pub mod sandbox`): `TRAMPOLINE_ARG = "__arbitrate_sandbox_landlock_exec"`, `TRAMPOLINE_FAIL_EXIT_CODE = 127`, `Capabilities { fs_write, network_deny }`, `Options { writable_dirs, allow_network }`, `SandboxError`, `capabilities()`, `available()`, `argv<S: AsRef<str>>`, `run_trampoline_if_requested()`, `encode_options`, `decode_options`。

- [ ] **Step 1: 先写失败测试（`crates/arbitrate-tools/tests/sandbox_trampoline.rs`）**

`main()` 首行调 `run_trampoline_if_requested()`，支持探针模式与 libtest 标志（`-q`/`--quiet`/`--list`/`--ignored`/`--nocapture`/过滤词），测试目录建于 `env!("CARGO_TARGET_TMPDIR")`（在 `temp_dir()` 与 `/private/tmp` 之外）。先运行确认 FAIL。

- [ ] **Step 2: 实现 `sandbox.rs` 与三平台子模块**

macOS 用 `/usr/bin/sandbox-exec --` + 控制字符（含 DEL）与尾斜杠校验；Linux 用 `landlock 0.4.8` `HardRequirement` + `AccessFs::from_write(ABI::V3)` + `/dev/null` 文件掩码 + `args_os()` + `allow_network=false` 双层 fail-closed；Windows/其他 `Capabilities { false, false }`；明确 M2.4 D1 产品二进制 `arbitrate` 接线与端到端验收交接。

- [ ] **Step 3: 补齐三平台实测（含 macOS 同真实回环监听端口 `allow_network=true` 成功 vs `false` 失败双对照、Linux ABI V3 外部文件截断拒绝与 `allow_network=false` `exit(127)`）**

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --lib sandbox -- -q && cargo test -p arbitrate-tools --locked --test sandbox_trampoline -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 4**

```sh
git add crates/arbitrate-tools/Cargo.toml crates/arbitrate-tools/src/lib.rs crates/arbitrate-tools/src/sandbox.rs crates/arbitrate-tools/src/sandbox/ crates/arbitrate-tools/tests/sandbox_trampoline.rs
git commit -m "feat(tools): 实现三平台沙箱能力矩阵与 Linux Landlock trampoline"
```

---

### Task 5: 会话级后台任务管理、单所有者清理与三平台零竞态进程树（`arbitrate-tools::bgjob`）

**Files:**
- Create: `crates/arbitrate-tools/src/bgjob.rs`
- Create: `crates/arbitrate-tools/src/bgjob/{ring,proc_unix,proc_windows,proc_other}.rs`
- Create: `crates/arbitrate-tools/tests/bgjob.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`

**Interfaces:**
- Consumes: `crate::cancel::CancelSignal`, `tokio::{process, io, sync, time}`, `regex::bytes::Regex`, Unix `libc 0.2.191`, Windows `kernel32` FFI
- Produces (`pub mod bgjob`):
  ```rust
  pub const DEFAULT_RING_CAP: usize = 64 * 1024;
  pub const DEFAULT_FOREGROUND_HEAD_CAP: usize = 8 * 1024;
  pub const DEFAULT_MAX_JOBS: usize = 8;
  pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
  pub const MAX_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
  pub const POST_KILL_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
  pub const DESCENDANT_EXIT_TIMEOUT: Duration = Duration::from_secs(2);
  pub const PIPE_READER_JOIN_TIMEOUT: Duration = Duration::from_secs(1);
  pub const FAILED_CLEANUP_PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum Status {
      Running,
      Terminating,
      Exited,
      Killed,
      CleanupFailed,
  }
  impl Status {
      pub fn as_str(&self) -> &'static str;
      pub fn is_terminal_clean(&self) -> bool; // Exited | Killed
      /// 仅当清理已验证完成（Exited | Killed）才释放作业槽；CleanupFailed 资源可能仍存活，必须继续计入槽位。
      pub fn occupies_slot(&self) -> bool;     // Running | Terminating | CleanupFailed
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum WaitReason { Exited, Matched, Timeout, Cancelled }
  impl WaitReason { pub fn as_str(&self) -> &'static str; }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct PollResult {
      pub window: Vec<u8>,
      pub dropped: u64,
      pub status: Status,
      pub exit_code: i32,
      pub elapsed: Duration,
      pub cleanup_error: Option<String>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct WaitResult {
      pub window: Vec<u8>,
      pub dropped: u64,
      pub status: Status,
      pub exit_code: i32,
      pub elapsed: Duration,
      pub reason: WaitReason,
      pub cleanup_error: Option<String>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum BgJobError {
      TooManyJobs { running: usize, max: usize },
      UnknownJob { id: String, known: Vec<String> },
      InvalidRegex { pattern: String, error: String },
      ShuttingDown,
      SpawnFailed(String),
      KillFailed(String),
      Cancelled(Box<WaitResult>),
  }

  pub type KillerFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

  pub struct Job { /* id, command, start, ring, state Mutex, seq: watch::Sender<u64>, owner_done: watch + fmt::Debug */ }
  impl Job {
      pub fn id(&self) -> &str;
      pub fn command(&self) -> &str;
      pub fn status(&self) -> Status;
      pub fn cleanup_error(&self) -> Option<String>;
      pub fn write_output(&self, data: &[u8]);
      /// 供纯内存单测或非托管调用方设置可重试 killer（托管作业由单所有者 `process_owner_task` 独占管理）。
      pub fn set_killer(&self, killer: KillerFn);
      pub fn finish(&self, exit_code: i32);
  }

  pub struct Manager { /* jobs + shutting_down Mutex, counter, ring_cap, max_jobs + Default + Drop + fmt::Debug */ }
  impl Manager {
      pub fn new() -> Self;
      pub fn with_config(ring_cap: usize, max_jobs: usize) -> Self;
      /// 进程无关作业创建（兼容上游纯内存单测）。
      pub fn launch(&self, command: impl Into<String>) -> Result<Arc<Job>, BgJobError>;
      /// 托管进程作业原子启动：创建 `spawn_pending = true` 作业并移交单所有者 `process_owner_task`，
      /// 启动期间任何 `kill`/`shutdown` 均挂起等待所有者完成清理后再发布终态；
      /// 若 `ProcessTree::spawn` 返回 `SpawnError { uncleaned: Some(tree), .. }`，则移交 `process_owner_task` 置 `CleanupFailed` 续占槽位。
      pub fn launch_process(&self, command: impl Into<String>, spec: &SpawnSpec) -> Result<Arc<Job>, BgJobError>;
      /// 供 Plan 5 前台 `bash` 使用的全生命周期会话托管启动入口：
      /// 锁内先检查 `shutting_down` 并立即在 `state.foreground` 登记 `spawn_pending = true` 的前台条目（不占后台 `max_jobs` 槽位）；
      /// 无论启动中、回滚失败还是启动成功后运行期间，均由专属 `process_owner_task` 持续跟踪直至确认清理完成（`Exited`/`Killed`），
      /// 任何时刻调用 `Manager::shutdown().await` 均会终止并等待该前台进程结算。
      pub fn spawn_foreground(
          &self,
          command: impl Into<String>,
          spec: &SpawnSpec,
      ) -> Result<ForegroundJob, BgJobError>;
      /// 显式兜底托管入口：将外部持有的未退出待回收 `ProcessTree` 收编进会话级 `Manager`（不受 `max_jobs` 阻断，置 `Status::CleanupFailed`）。
      pub fn adopt_uncleaned(
          &self,
          command: impl Into<String>,
          tree: ProcessTree,
          reason: impl Into<String>,
      ) -> Arc<Job>;
      pub fn get(&self, id: &str) -> Option<Arc<Job>>;
      pub fn poll(&self, id: &str) -> Result<PollResult, BgJobError>;
      pub async fn wait(
          &self,
          id: &str,
          until_regex: Option<&str>,
          timeout: Option<Duration>,
          cancel: Option<CancelSignal>,
      ) -> Result<WaitResult, BgJobError>;
      /// 异步终止并等待单所有者完成清理与后代退出校验后返回（同步场景另提供 `kill_blocking` / `Drop` 兜底）。
      pub async fn kill(&self, id: &str) -> Result<(), BgJobError>;
      pub async fn shutdown(&self) -> Vec<(String, BgJobError)>;
  }

  /// 前台进程输出头尾快照（供 Plan 5 `bash` 兑现 8 KiB 头部 + 尾部与精确省略量契约）。
  /// 注意区分「采集缺口」与「Plan 5 渲染省略」：当 `total_bytes <= (head.len() + tail.len()) as u64`
  ///（例如总输出 65 KiB 时 8 KiB 头部与 64 KiB 尾环存在 7 KiB 重叠），采集缺口为 0（完整覆盖全量输出）；
  /// Plan 5 再按本地上游 `bash.go` 的 `32 KiB`（8 KiB 头 + ~24 KiB 尾）规则自行计算渲染省略量。
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct ForegroundOutput {
      /// 从进程启动第 1 字节起最多保留 `head_cap`（默认 `DEFAULT_FOREGROUND_HEAD_CAP = 8 KiB`），写满后永不被覆盖。
      pub head: Vec<u8>,
      /// 环形缓冲当前保留的尾部窗口（最多 `ring_cap`，默认 64 KiB），覆盖区间 `[total_bytes - tail.len(), total_bytes)`。
      pub tail: Vec<u8>,
      /// 累计输出总字节数。
      pub total_bytes: u64,
  }
  impl ForegroundOutput {
      /// `head` 与 `tail` 之间真实缺失的字节数：`total_bytes.saturating_sub((head.len() + tail.len()) as u64)`。
      /// 返回 `0` 表示 `head` 与 `tail` 拼接/去重后覆盖全部原始输出（含 65 KiB 重叠情形）。
      pub fn capture_gap_bytes(&self) -> u64;
  }

  /// 会话托管的前台进程句柄（供 Plan 5 前台 `bash` 使用，全生命周期受 `Manager::shutdown()` 持续跟踪直至确认退出，
  /// 并从进程启动首字节起同步保留 8 KiB 头部缓冲与 64 KiB 尾部环形缓冲）。
  pub struct ForegroundJob { /* 持有 Arc<Job> 与 kill_tx */ }
  impl ForegroundJob {
      pub fn id(&self) -> &str;
      pub fn status(&self) -> Status;
      pub fn poll(&self) -> PollResult;
      /// 返回从进程启动首字节起保留的头部（默认 8 KiB）+ 尾部窗口 + 累计总字节数（首次 `poll`/`wait` 前即已保留）。
      pub fn head_tail_snapshot(&self) -> ForegroundOutput;
      pub async fn wait(
          &self,
          timeout: Option<Duration>,
          cancel: Option<CancelSignal>,
      ) -> Result<WaitResult, BgJobError>;
      pub async fn kill(&self) -> Result<(), BgJobError>;
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct SpawnSpec {
      pub program: PathBuf,
      pub args: Vec<String>,
      pub cwd: Option<PathBuf>,
      pub env: Option<Vec<(String, String)>>,
  }

  /// `ProcessTree::spawn` 的结构化启动错误：回滚失败或超时时携带唯一待回收句柄，禁止调用方静默丢弃。
  #[derive(Debug)]
  pub struct SpawnError {
      pub message: String,
      /// 回滚确认退出或尚未创建进程时为 `None`；
      /// Windows 启动回滚终止/等待失败或超时时为 `Some(tree)`（仍持有 `hProcess` 及可选 `hJob`），
      /// 后台路径由 `Manager::launch_process` 接管，前台 `bash` 经 `Manager::adopt_uncleaned` 移交或本地重试 `terminate_and_verify_reap()`。
      pub uncleaned: Option<ProcessTree>,
  }
  impl fmt::Display for SpawnError { /* ... */ }
  impl std::error::Error for SpawnError {}

  /// 三平台独立进程树原语（供 `bgjob` 单所有者与 Plan 5 前台 `bash` 共用）。
  pub struct ProcessTree { /* 平台独占句柄，禁止对外泄漏裸 PGID */ }
  impl ProcessTree {
      pub fn spawn(spec: &SpawnSpec) -> Result<Self, SpawnError>;
      pub fn take_stdout(&mut self) -> Option<PipeReader>;
      pub fn take_stderr(&mut self) -> Option<PipeReader>;
      /// 等待直接子进程退出（Unix `waitid(WNOWAIT)` 不提前 reap）。
      pub async fn wait_leader_exit(&mut self) -> Result<i32, BgJobError>;
      /// 独占终止并**验证组/Job 后代已退出** + reap 组长（内置不可逆 `leader_reaped` 状态）：
      /// Unix：仅当 `!leader_reaped` 时执行 `killpg(pgid, SIGKILL)`（组长 `WNOWAIT` 未 reap 锁死 PGID）→ `waitpid` reap 组长 → 不可逆置 `leader_reaped = true`；此后（含任意次重试）永久禁止发破坏性信号，仅执行只读 `killpg(pgid, 0) == ESRCH` 轮询验证同进程组已清空；
      /// Windows：`TerminateJobObject` → 轮询 `QueryInformationJobObject(JobObjectBasicAccountingInformation)` 确认 `ActiveProcesses == 0`（`DESCENDANT_EXIT_TIMEOUT`）→ `WaitForSingleObject(hProcess)`。
      pub async fn terminate_and_verify_reap(&mut self) -> Result<(), String>;
  }
  ```

- [ ] **Step 1: 先写失败测试（`crates/arbitrate-tools/tests/bgjob.rs`）**

编写覆盖 `RingBuffer`、启动期与 `shutdown()`/`kill()` 交错（验证绝不在进程所有者清理前提前报 `Killed`）、终止失败转 `CleanupFailed`（**断言 `CleanupFailed` 仍计入 `max_jobs` 槽位拒启新作业，待重试清理转 `Killed`/`Exited` 后才释放槽位**）、**Unix 首次清理已成功 reap 组长但进程组探测超时转 `CleanupFailed` 后再次 `kill()`/`shutdown()` 重试（断言绝不再次发 `SIGKILL`，仅只读观察并在后代退出后成功收尾）**、**终止失败且管道写端仍打开时在有界时间内发布 `CleanupFailed`（不卡死）**、并发 `kill()`/`shutdown()`、直接子进程带关闭了全部 stdio fd 的长期孙进程早退（含输出管道提前 EOF 与占管超时双场景）并用独立于管道的 `kill(grandchild_pid, 0) == ESRCH` / Job 进程检查验收后代真正退出、以及 Windows+Unix 并发多作业管道独立 EOF 的失败测试。运行 `cargo test -p arbitrate-tools --locked --test bgjob`，确认 FAIL。

- [ ] **Step 2: 实现 `bgjob.rs`、`ring.rs` 及三平台进程树模块**

核心实现细节：
1. **启动期间终止交接（P1-2 核心修复）**：
   - 托管作业（`launch_process` 及内部测试钩子 `launch_process_with_hook`）在 `Manager` 锁内先检查 `shutting_down`（已关闭返 `ShuttingDown`），创建带 **`spawn_pending = true`** 的 `Job` 句柄插入 `jobs`；
   - 当 `kill(id).await` 或 `shutdown().await` 在 `spawn_pending == true` 时到达：
     - 将 `status` 切为 `Status::Terminating`、`kill_requested = true`、递增 `seq_tx`；
     - **绝不把“尚无 killer”当作成功并发布 `Killed`**——而是持续等待 `seq_rx` 离开 `Terminating`（由进程所有者完成创建前中止或创建后终止+校验+reap 发布最终态 `Killed`/`Exited`/`CleanupFailed`）后才返回真实 `Result`！
   - 若启动者在真正 `ProcessTree::spawn` 之前就观测到 `kill_requested == true`，直接置 `spawn_pending = false`、转 `Status::Killed`（零 OS 进程创建）并唤醒等待者；若在 `ProcessTree::spawn` 期间收到 `kill_requested == true`，立即把新建 `ProcessTree` 交给单所有者执行 `terminate_and_verify_reap()`，仅在验证后代退出并 reap 后才发布 `Status::Killed`！
   - 纯内存手动作业（`Manager::launch`，`spawn_pending == false`）仍走可重试 `KillerFn` 状态机（无 killer 立即转 `Killed`，有 killer 则在 `Terminating` 执行并按结果转 `Killed` 或 `CleanupFailed`）。
2. **单所有者统一终止与 reap + 不可逆 `leader_reaped` 状态 + 槽位含 `CleanupFailed` + 失败分支有界管道收尾（P1-2 / P2-3 核心修复）**：
   - 每条托管作业由唯一的 `process_owner_task` 独占 `ProcessTree`，**任何外部路径均不直接操作数字 PGID 或调用 `killpg`/`TerminateJobObject`**；
   - `Manager::kill(id)` / `shutdown()` 仅通过 `kill_tx.send(true)` 通知 `process_owner_task` 并等待作业脱离 `Terminating`（若处于 `CleanupFailed` 则再次触发所有者重试 `terminate_and_verify_reap()`）；
   - **槽位核算不变量（P2-3 核心修复）**：`Status::occupies_slot()` 包含 **`Running | Terminating | CleanupFailed`**；作业只要未达到已验证清理完成态（`Exited | Killed`），其并发槽位一律保留占用，直到重试清理成功转入 `Exited`/`Killed` 才释放，杜绝连续清理失败突破 `max_jobs` 导致孤儿进程/读线程无限增长；
   - **Unix（`proc_unix.rs`，不可逆 `leader_reaped` 状态与独立于管道的只读观察）**：
     - 维护不可逆状态枚举 `enum UnixTreePhase { Live, LeaderReapedObserving { pgid: i32 }, Clean }`（`leader_reaped` 一经置位永不回退）；
     - `wait_leader_exit()` 经 `libc::waitid(P_PID, pid, &mut siginfo, WEXITED | WNOWAIT)` 等待直接子进程退出**而不 reap**（证明 `pgid == pid` 仍被内核锁定，绝无 PID/PGID 复用风险）；
     - `terminate_and_verify_reap()`：
       1. 若状态为 `Clean` 直接返回 `Ok(())`；
       2. **仅当状态为 `Live`（组长尚未 reap）时**执行破坏性清理：发送 `libc::killpg(pgid, libc::SIGKILL)`（`0`/`ESRCH` 以外直接报 `Err`）→ 若组长尚未退出则 `waitid(WNOWAIT)` 等组长进入僵尸态后再补发一次 `libc::killpg(pgid, libc::SIGKILL)` 消除 `fork` 竞争窗口 → 调用 `child.wait().await`（`waitpid`）reap 组长自身 → **不可逆迁移到 `UnixTreePhase::LeaderReapedObserving { pgid }`**；
       3. **进入 `LeaderReapedObserving { pgid }` 后（包括本次及未来任意次 `kill()`/`shutdown()` 重试）**：**永久禁止调用 `killpg(pgid, SIGKILL)` 或任何破坏性信号**，仅执行**只读探测 `libc::killpg(pgid, 0)`** 轮询（最长 `DESCENDANT_EXIT_TIMEOUT = 2s`）：返回 `ESRCH` 即不可逆转入 `Clean` 返回 `Ok(())`（完全不依赖管道/fd，即使后代关闭了全部文件描述符也能准确检出），超时仍非 `ESRCH` 则停留在 `LeaderReapedObserving` 并报 `Err("process group still has live members")` 转 `CleanupFailed`；
       4. **明确登记 Unix OS 边界**（同步写入 §B1）：非特权 POSIX 进程组语义保证清理与验证留在作业进程组内的全部直接子进程及后代，但无法追踪主动调用 `setsid()`/`setpgid()` 脱离原进程组的孤儿进程（区别于 Windows Job Object 的全树强制继承）。
   - **Windows（`proc_windows.rs`，含 P1 挂起进程启动失败回收与回滚失败保权保槽契约）**：
     - `SPAWN_LOCK` 保护下用 `STARTUPINFOEXW` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 严格限定仅继承本作业 3 个 stdio 句柄，以 `EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT` 启动后立即 `AssignProcessToJobObject` 再 `ResumeThread`；
     - **挂起进程两处启动失败的明确回收与保权契约（由 `PendingWindowsProcess` 统一收口，绝不在未确认退出时丢弃唯一进程句柄或释放槽位）**：
       1. **`AssignProcessToJobObject(hJob, hProcess)` 失败**（进程尚未入 Job）：尝试 `TerminateProcess(hProcess, 1)` 并 `WaitForSingleObject(hProcess, DESCENDANT_EXIT_TIMEOUT)`；
       2. **`ResumeThread(hThread)` 失败（返回 `u32::MAX`）**（进程已入 Job 但未恢复）：尝试 `TerminateJobObject(hJob, 1)`（失败回退 `TerminateProcess(hProcess, 1)`）并轮询 `QueryInformationJobObject(JobObjectBasicAccountingInformation)` 确认 `ActiveProcesses == 0` 且 `WaitForSingleObject(hProcess, DESCENDANT_EXIT_TIMEOUT)`；
       3. **分支 A — 回滚确认退出**（终止成功、收到 `WAIT_OBJECT_0`，且若已入 Job 则 `ActiveProcesses == 0`）：依次 `CloseHandle(hThread)`、`CloseHandle(hProcess)`、`CloseHandle(hJob)` 与管道读写端句柄 → `ProcessTree::spawn` 返回 **`Err(SpawnError { message, uncleaned: None })`**；后台 `Manager::launch_process` 移除该占位作业并释放并发槽位，返回 `Err(BgJobError::SpawnFailed(message))`；
       4. **分支 B — 回滚失败或超时**（`TerminateProcess`/`TerminateJobObject` 返回失败，或 `WaitForSingleObject` 返回 `WAIT_TIMEOUT`/`WAIT_FAILED`，或 `ActiveProcesses > 0`）：
          - **绝不关闭 `hProcess`（及已关联的 `hJob`）唯一回收句柄！**
          - 关闭无用管道句柄与 `hThread` 后，将仍持有 `hProcess`（与可选 `hJob`）的未退出实例包装为 `ProcessTree` 放入 **`Err(SpawnError { message, uncleaned: Some(tree) })`** 返回给调用方：
            - **后台路径（`Manager::launch_process`）**：收到 `uncleaned: Some(tree)` 后**绝不移除占位作业或释放并发槽位**，立即将 `tree` 移交给该作业的 `process_owner_task` 并将作业置为 `Status::CleanupFailed(message)`（持续计入并发上限），向调用方返回 `Err(BgJobError::SpawnFailed(format!("job {id} spawn rollback incomplete: {message}")))`；
            - **前台路径（Plan 5 前台 `bash` 统一走 `Manager::spawn_foreground` 全生命周期持续登记至确认退出）**：
              - `Manager` 在同一状态锁内同时维护 `jobs`（后台作业，受 `max_jobs` 上限约束）与 `foreground`（前台作业，不占后台 `max_jobs` 槽位，**从启动前登记一直持续跟踪到确认退出并清理完成**）；
              - `Manager::spawn_foreground(cmd, spec)` 在锁内先检查 `shutting_down`（已关闭返 `Err(BgJobError::ShuttingDown)` 零进程创建），否则立即创建带 `spawn_pending = true` 的前台 `Job` 插入 `state.foreground`；
              - 锁外执行 `ProcessTree::spawn(spec)`：
                - 若返回 `Err(SpawnError { message, uncleaned: None })`：锁内从 `state.foreground` 移除占位条目，返 `Err(BgJobError::SpawnFailed(message))`；
                - 若返回 `Err(SpawnError { message, uncleaned: Some(tree) })`：**保留在 `state.foreground` 中**，将 `tree` 移交给专属 `process_owner_task` 并将状态置为 `Status::CleanupFailed(message)`（`spawn_pending = false`），唤醒可能正在等待的 `shutdown()`，向调用方返 `Err(BgJobError::SpawnFailed(..))`；
                - **若返回 `Ok(tree)`**：将 `tree` 移交给专属 `process_owner_task`（继续留在 `state.foreground` 持续跟踪！）；前台 `Job` 在 `write_output` 写入路径上**从首字节起同步写入固定上限 `head` 缓冲（默认 `DEFAULT_FOREGROUND_HEAD_CAP = 8 KiB`，写满后永不覆盖）+ 累加 `total_bytes` + 写入 64 KiB `RingBuffer`**，确保短时高输出命令在首次 `poll()`/`wait()` 前绝不丢失开头 `8 KiB`；若启动期间已并发触发 `shutting_down` 或 `kill_requested`，单所有者立即执行终止+校验+reap 并向调用方返 `Err(BgJobError::ShuttingDown)`；否则返回 **`Ok(ForegroundJob)`** 给 Plan 5 前台 `bash`，供其读取实时流 `poll()`、取完整头尾快照 `head_tail_snapshot()`、`wait(timeout, cancel)` 或主动 `kill().await`——**全程没有一纳秒脱离 `Manager` 的跟踪范围**；
              - **`Manager::shutdown().await`**：锁内原子置 `shutting_down = true` 阻断后续所有前后台启动，随后对 **`state.jobs` 与 `state.foreground` 中全部未达干净终态（含 `spawn_pending` 启动中、`Running` 刚启动成功正在运行、以及 `CleanupFailed` 回滚失败残留）的条目一视同仁触发终止并等待单所有者完成 `terminate_and_verify_reap()` + 管道收尾**，将所有仍处于 `CleanupFailed` 的前/后台作业一并返回在 `Vec<(String, BgJobError)>` 中！
          - 后续调用 `Manager::kill(id)` 或 `Manager::shutdown()` 驱动 `process_owner_task` 重试终止与等待，**仅在真正确认进程退出（`WAIT_OBJECT_0` + `ActiveProcesses == 0`）后才关闭 `hProcess`/`hJob`、转入 `Status::Killed` 并释放作业槽位**！
       5. 提供 `#[cfg(test)]` 注入钩子分别模拟：① `AssignProcessToJobObject` 失败 + 回滚成功；② `ResumeThread` 失败 + 回滚成功；③ 启动失败后回滚终止/等待也失败或超时（`WAIT_TIMEOUT`），覆盖后台 `Manager::launch_process`、前台 `Manager::spawn_foreground`（含与 `Manager::shutdown().await` 并发交错，断言 `shutdown()` 等待该前台回滚登记完成并在返回 `Vec` 中明确包含该前台进程！）以及独立 `ProcessTree::spawn` 本地重试；④ **前台 `Manager::spawn_foreground` 启动成功后立即调用 `Manager::shutdown().await`**，断言前台进程绝不脱离跟踪范围，立即被 `shutdown()` 终止并验证全树退出，`ForegroundJob::wait()` 观察到 `Status::Killed`！
     - `terminate_and_verify_reap()`：对已入 Job 调 `TerminateJobObject(job, 1)` + `ActiveProcesses == 0` + `WaitForSingleObject(hProcess, ...)`（对未入 Job 的回滚移交句柄调 `TerminateProcess(hProcess, 1)` + `WaitForSingleObject(hProcess, ...)`），任一失败/超时均返 `Err` 保持 `CleanupFailed` 与句柄所有权；
   - **完整且有界的终止与可观察管道收尾顺序（P2-2 核心修复：超时绝不丢弃读任务句柄）**：
     - `process_owner_task` 始终以 `stdout_task: Option<JoinHandle<()>>`、`stderr_task: Option<JoinHandle<()>>` 保留未退出读任务的句柄与取消控制（`stop_reading` / Windows 读端句柄），**绝不 detach/丢弃句柄**；封装统一辅助 `try_join_pipes_bounded(&mut stdout_task, &mut stderr_task, stop_reading, timeout) -> bool`：
       - 若读任务在 `timeout`（进程清理成功时 `PIPE_READER_JOIN_TIMEOUT = 1s`，失败时 `FAILED_CLEANUP_PIPE_DRAIN_TIMEOUT = 500ms`）内全部退出，将对应 `Option<JoinHandle<()>>` 置 `None` 并返回 `true`；
       - 若仍有读任务超时未退（Windows 辅以 `CancelIoEx` 循环 / Unix `abort()`），**不丢弃句柄——把尚未退出的 `Some(handle)` 原样保留在 `process_owner_task` 中并返回 `false`**，以便立刻发布 `Status::CleanupFailed` 令调用方有界返回，同时保留未来可观察的完成证据！
     - **释放槽位的双充分条件不变量**：`process_owner_task` 在收到后续 `kill()`/`shutdown()` 重试（或读任务自行退出时后台清理 `Option`）时，先确认 `tree.terminate_and_verify_reap().await` 返回 `Ok(())`，再调用 `try_join_pipes_bounded(...)` 复核剩余读任务——**仅当「进程清理已验证完成」且「`stdout_task.is_none() && stderr_task.is_none()`（全部读任务已确认退出）」同时成立时，才发布 `Status::Killed`/`Status::Exited` 并释放作业槽位！** 任一未完成即保持 `Status::CleanupFailed` 与槽位占用；
     - **显式 `kill` 路径**：收到 `kill_tx == true` → 先执行 `let cleanup = tree.terminate_and_verify_reap().await;` → 调用 `try_join_pipes_bounded(..., if cleanup.is_ok() { 1s } else { 500ms })` → 双条件均满足发 `Status::Killed`，否则发 `Status::CleanupFailed` 并保留未退读任务句柄等待后续重试；
     - **自然退出路径（提前 EOF 与超时双分支均必清理！）**：`wait_leader_exit()` 返回退出码 `code` → 先在 `POST_KILL_PIPE_DRAIN_GRACE`（250ms）内尝试等待 `stdout_task` / `stderr_task` 自然排干：
       - **分支 A（250ms 内提前收到 EOF，`stdout_task`/`stderr_task` 已全部置 `None`）**：无条件执行 `let cleanup = tree.terminate_and_verify_reap().await;`，按结果发布 `Status::Exited` 或 `Status::CleanupFailed`；
       - **分支 B（250ms 超时仍有孙进程占管）**：先执行 `let cleanup = tree.terminate_and_verify_reap().await;` → 调用 `try_join_pipes_bounded(...)` → 双条件均满足发 `Status::Exited`，否则发 `Status::CleanupFailed` 并保留未退读任务句柄等待后续重试。
3. **`wait` 与 `Drop`**：锁内先改状态/缓冲再递增 `seq_tx`，`wait` 用 `watch<u64>` + `regex::bytes::Regex` + 归一化 `Some("")`/`Duration::ZERO` + `Err(BgJobError::Cancelled(..))`；`Manager::Drop` 向全部存活任务发 `kill_tx.send(true)` 触发收尾。

- [ ] **Step 3: 补齐全部 14 项上游测试行为 + 前台 `ForegroundJob` 头部保留测试（① 65 KiB 输出验证 8 KiB 头与 64 KiB 尾环重叠时 `capture_gap_bytes() == 0` 无误报；② 首次 `poll()`/`wait()` 前短时输出 `> 128 KiB` 时 `head_tail_snapshot()` 完整保留头 8 KiB 标记、尾 64 KiB 标记且 `capture_gap_bytes()` 与 `total_bytes` 精确匹配） + 启动/关闭交错测试（含前台 `Manager::spawn_foreground` 启动成功后立即调用 `Manager::shutdown().await` 验证前台进程持续在管并被终止收尾、以及前台回滚失败/超时与 `shutdown()` 并发交错并在返回结果中包含该前台进程） + Windows 分别注入 `AssignProcessToJobObject` 失败、`ResumeThread` 失败及启动失败后回滚终止/等待也失败或超时（`WAIT_TIMEOUT`）三场景（覆盖后台 `launch_process`、前台 `spawn_foreground` 与独立 `ProcessTree::spawn` 本地重试） + `CleanupFailed` 仍占槽位且须进程与保留的读任务句柄均确认退出后才释放槽位 + Unix 首次 reap 成功但验证超时后再次重试仅做只读观察（零二次 `SIGKILL`）并在后代退出后恢复终态 + 终止失败且管道写端仍打开时 500ms 有界发布不卡死 + 早退直接子进程带已关 stdio fd 的长期孙进程（覆盖提前 EOF 与占管超时双分支，且以独立于管道的 `kill(grandchild_pid, 0) == ESRCH` / Job 检查验收后代退出） + 4 作业并发管道独立 EOF**

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --test bgjob -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 5**

```sh
git add crates/arbitrate-tools/src/lib.rs crates/arbitrate-tools/src/bgjob.rs crates/arbitrate-tools/src/bgjob/ crates/arbitrate-tools/tests/bgjob.rs
git commit -m "feat(tools): 实现单所有者可验证进程树清理与会话级后台任务管理"
```

---

### Task 6: 防盲写文件观测存储（`arbitrate-tools::fsobserve`）

**Files:**
- Create: `crates/arbitrate-tools/src/fsobserve.rs`
- Create: `crates/arbitrate-tools/tests/fsobserve.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`

**Interfaces:**
- Consumes: `crate::permission::FileIdentity`（或复用共享句柄身份辅助），`std::{collections::HashMap, fs, io, path, sync::Mutex, time::SystemTime}`
- Produces (`pub mod fsobserve`):
  - `Status::{Ok, Unseen, Stale, Elided}`、`Token`（`from_file(&fs::File)` / `from_metadata(&fs::Metadata)` / `from_identity(FileIdentity)` / `matches(&Token)`）、`Decision`（`matches_file(&fs::File)` / `matches(&fs::Metadata)`）、`Store::{new, observe_token, note_elided_token, observe, note_elided, forget, plan, check, plan_opt, check_opt}`、`explain`。

- [ ] **Step 1: 先写失败测试（`crates/arbitrate-tools/tests/fsobserve.rs`）**

覆盖新文件放行、未读拒绝、已读放行、外部修改 `Stale`、`Elided` 与 `Stale > Elided`、Unix `(dev, ino)` 与 Windows NTFS `GetFileInformationByHandle` 同 size+mtime 原子 rename-over、以及读后登记前文件被替换回归（`observe_token` 拒写 `Stale`）。运行确认 FAIL。

- [ ] **Step 2: 实现 `crates/arbitrate-tools/src/fsobserve.rs` 并在 `lib.rs` 导出**

Unix 取 `MetadataExt::{dev, ino}`；Windows `from_file` 与 `Store::plan` 取 `GetFileInformationByHandle` `(volume_serial, file_index)`（NTFS 可检出同长度同 mtime 替换；仅持 `Metadata` 无句柄或 FAT 卷明确降级为 `(size, mtime)` 并同步写入 §B1）；`Token::matches` 统一对 `modified == None` fail-closed。

- [ ] **Step 3: 补齐全部 22 项上游测试行为 + 读后登记前替换回归 + 三平台同 size+mtime 替换回归 + 20 线程并发测试**

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --test fsobserve -- -q`
Expected: PASS。

- [ ] **Step 4: 提交 Task 6**

```sh
git add crates/arbitrate-tools/src/lib.rs crates/arbitrate-tools/src/fsobserve.rs crates/arbitrate-tools/tests/fsobserve.rs
git commit -m "feat(tools): 实现跨平台句柄绑定 O(1) 防盲写文件观测存储"
```

---

### Task 7: 轻量 LSP 客户端、三语言会话级管理器与 Plan 4 全量验收（`arbitrate-tools::lspclient`）

**Files:**
- Create: `crates/arbitrate-tools/src/lspclient.rs`
- Create: `crates/arbitrate-tools/src/lspclient/{framing,types,client,manager}.rs`
- Create: `crates/arbitrate-tools/tests/lspclient.rs`
- Modify: `crates/arbitrate-tools/src/lib.rs`
- Modify: `docs/plans/m2-headless-agent.md`（同步 §B1 L155/L159/L160、§B2 L185 `Skill` 分析态跳过遥测、§M2.4 D1 真实二进制 trampoline 交接）
- Post-CI Acceptance: `docs/MIGRATION.md` (§3 Plan 4 状态), `docs/archive/m2-plan4-tools-foundation/README.md`

**Interfaces:**
- Consumes: `arbitrate_core::childenv::sanitized`, `crate::cancel::{CancelSignal, CancelSource}`, `tokio::{io, process, sync, time}`, `serde`, `serde_json`
- Produces (`pub mod lspclient`):
  ```rust
  pub const DEFAULT_INIT_TIMEOUT: Duration = Duration::from_secs(30);
  pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
  pub const DEFAULT_CANCEL_DRAIN_GRACE: Duration = Duration::from_secs(2);
  pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
  pub const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
  pub const MAX_HEADER_LINES: usize = 64;
  pub const MAX_OUTBOUND_QUEUE_MESSAGES: usize = 64;
  pub const MAX_OUTBOUND_QUEUE_BYTES: usize = 16 * 1024 * 1024;
  // CallOptions, ServerConfig, Position, Range, Location, MissingBinaryError, LspError,
  // LanguageSpec, detect_language, path_to_uri, uri_to_path, LaunchHandle, LauncherFn, CloseAttempt,
  // Client::{start_server, from_io, set_cancel_drain_grace, call, notify, initialize, did_open, did_close, references, sync_and_references, shutdown, begin_close, close, is_alive},
  // Manager::{new, with_launcher, references, shutdown(&self) -> Vec<(String, LspError)>}
  ```

- [ ] **Step 1: 先写失败测试（`crates/arbitrate-tools/tests/lspclient.rs`）**

编写覆盖：有界 `Content-Length` framing、并发多生产者入队严格不突破 16 MiB 预算且满队 fail-closed `QueueFull`、冷启动超时/`initialize` 失败在会话保持开启时立即回收已创建子进程并允许同语言立即重启、**已创建子进程尚未返回 `Client`（含在 `spawn_server` 同步创建临界区瞬间触发 `shutdown()` / `abort()` 的“进程已创建、登记尚未完成”窗口）的挂起 launcher 经 `shutdown().await` 100% 登记并由 `coordinator_task` 彻底回收（不被 `abort()` 打断）**、以及同 URI 取消后延迟旧请求双场景（① 宽限内旧请求回复 → 同连接安全复用发 `didClose`→`didOpen(v2)`；② 在旧连接关闭前就并发排入第二次查询进入旧客户端 URI 锁队列，宽限到期排干任务关闭旧连接并释放锁后，验证第二次查询收到 `ClosedBeforeSend` 并在原取消信号与统一剩余截止时间下自动驱逐旧条目、冷启动新实例干净打开 v2 返回结果，且旧连接零 `didClose`/`didOpen(v2)` 帧）与不同 URI 并发屏障的失败测试。运行确认 FAIL。

- [ ] **Step 2: 实现 `lspclient.rs` 与子模块 `framing.rs` / `types.rs` / `client.rs` / `manager.rs`**

核心实现细节：
1. **`framing.rs`**：8 KiB 行上限、64 行头上限、64 MiB 帧上限、纯 ASCII 数字 `Content-Length`、拒冲突重复头、EOF 映射 `Closed`。
2. **`client.rs`（CAS+RAII 原子字节预算、每 URI 串行与取消排干窗口、显式 reap）**：
   - `start_server` 经 `childenv::sanitized(&[])` + `split_once('=')` 构造环境，`kill_on_drop(true)` 兜底；
   - **CAS+RAII 原子字节预算**：`queued_bytes.fetch_update(AcqRel, Acquire, ...)` 原子预留 `MAX_OUTBOUND_QUEUE_BYTES`（16 MiB），`QueuedFrame::Drop` 在 `try_send` 失败、帧写完、通道关闭时自动归还，`read_loop` 仅 `try_send` 零阻塞，满队/超预算立即返 `LspError::QueueFull` 并 `inner.fail(..)` 收尾连接；
   - **每 URI 串行 + 取消后有界排干与超时断连隔离 + 已排队查询重选连接（P2-2 核心修复）**：
     - `ClientInner` 维护 `uri_locks: std::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>` 与可配置 `cancel_drain_grace`（默认 `2s`）；
     - `sync_and_references` 获取 `OwnedMutexGuard<()>`（等待锁时可被 `opts.cancel` / `deadline` 中断）后，**在发送任何帧之前先复核 `self.is_alive()`**：若此时连接已被排干任务或对端关闭，立即返回 **`LspError::ClosedBeforeSend`**（精确区分“尚未向旧连接发任何帧”与“发帧后中途断连”）；否则执行 `didClose? → didOpen → 发送 references(id)`；
     - **正常返回**：收到响应后立即释放 `OwnedMutexGuard`；
     - **请求已发出后遭遇本地取消或超时**：
       1. 立即尽力发送 LSP 标准 **`$/cancelRequest { id }`** 通知；
       2. **将 `(client_handle, uri_guard, response_rx, pending_guard)` 移交后台排干任务**，调用方立即收到 `Err(LspError::Cancelled)` / `Err(LspError::Timeout)`；
       3. 后台排干任务继续持有 `uri_guard` 并等待旧请求回复（最长 `cancel_drain_grace`）：
          - **宽限内收到旧请求 `id` 的服务端回复（`-32800 RequestCancelled` 或延迟响应，丢弃结果）或连接已关闭**：清理 `pending[id]` 并释放 `uri_guard`，健康连接保持可复用，随后同 URI 下一次查询发 `didClose`→`didOpen(v2)`；
          - **宽限到期旧请求仍未回复且连接仍存活**：为彻底保持同 URI 版本隔离且杜绝跨 URI 并发重入或偷跑第二轮回收，排干任务按严格三步执行（统一使用批次结构 `ClosingAttempt { client, round, attempt_rx }` 与 **`EntryState::Closing { batch_id, attempts }`**，单客户端即 `attempts.len() == 1` 的单元素批次）：
            1. **先在 `Manager` 锁内开启单元素关闭批次**：按 `Arc::ptr_eq` 确认 `entries[lang.id]` 为 `Ready(client)` 后，在锁内分配单调 `batch_id = next_batch_id; next_batch_id += 1`，同步调用 **`let attempt = client.begin_close();`**（零 `.await`）并将条目原子迁移为 **`EntryState::Closing { batch_id, attempts: vec![ClosingAttempt { client, round: attempt.round, attempt_rx: attempt.rx }] }`**；
            2. 释锁后 `await` 本批全部 **`attempt.attempt_rx`** 等待本轮 `reaper_task` 结算（不重复调 `begin_close()`）；
            3. 加锁按 **`cur.batch_id == batch_id`** 幂等提交本批结果后再释放 `uri_guard`：
               - `failed_clients.is_empty()`：移除该 `Closing` 条目（旧进程已 100% reap），随后释放 `uri_guard` 放行冷启动新实例；
               - `!failed_clients.is_empty()`：将该 `Closing` 条目原子迁移为 **`EntryState::CleanupFailed { clients: failed_clients, error }`**（仅保留失败客户端、阻断叠加重启），随后再释放 `uri_guard`！
       4. **`Manager::references` 全入口统一选取门禁（覆盖同 URI 排队查询、同语言不同 URI 并发查询与多客户端批量重试）**：
          - 入口即锁定统一绝对截止时间 `deadline = opts.timeout.map(|d| Instant::now() + d)` 与原 `opts.cancel`；
          - **选取客户端时对 `entries[lang.id]` 的四态统一处理（所有关闭形态均统一为 `EntryState::Closing { batch_id, attempts }`）**：
            - `Ready(client)` 且 `client.is_alive()` → 直接返回 `client`；
            - `Ready(client)` 且 `!client.is_alive()`（例如对端已崩溃或刚进入关闭）→ **绝不直接驱逐启动新实例**，先在锁内分配 `batch_id` 并同步调用 `client.begin_close()` 将条目原子迁移为单元素 **`EntryState::Closing { batch_id, attempts: vec![...] }`**，再走下方统一的 `Closing` 分支；
            - **`EntryState::Closing { batch_id, attempts }`（本批回收进行中，无论单元素还是多元素批次均走同一分支）** → 释锁后在原 `cancel` 与剩余 `deadline` 约束下**共同 `await` 本批全部 `attempt.attempt_rx.clone()`（绝不再调 `begin_close()` / `close()` 开启下一轮！）**：
              - 若等待期间本调用方 `cancel`/`deadline` 先触发 → 立即返回 `Cancelled`/`Timeout`，条目仍留在 `Closing { batch_id, .. }` 中（绝不驱逐或启动第二个进程！）；
              - 本批全部 `attempt_rx` 结算后，收集返回 `Err(err)` 的客户端为 `failed_clients`（返回 `Ok(())` 的已回收客户端不再保留），加锁按 **`cur.batch_id == batch_id`** 执行幂等提交（若条目已被其他同批等待者提交，则绝不覆盖）：
                - `failed_clients.is_empty()` → 移除该 `Closing` 条目，在剩余 `deadline` 内按需冷启动新实例；
                - `!failed_clients.is_empty()` → 原子迁移为 **`EntryState::CleanupFailed { clients: failed_clients, error }`**（**只保留失败者、剔除本批已成功回收的客户端**）并返回 `Err(LspError::CloseFailed(error))`（**所有同批等待者共享同一批次结果，绝不偷跑开启下一轮！**）；
            - **`EntryState::CleanupFailed { clients, .. }`（仅在上一批结果已提交后才允许开启下一批重试，且统一走锁内状态迁移！）** → 在 **`Manager` 锁内**分配新 `batch_id`、为 `clients` 中每个未回收 `client` 同步调用 `begin_close()` 构造 `attempts`，将条目原子迁移为 **`EntryState::Closing { batch_id, attempts }`**（绝不绕开 `Closing` 状态在锁外直接调 `client.close().await`！），再复用上方同一个 `Closing` 等待与提交分支；
          - 当同 URI 在旧连接关闭前已取到旧 `Arc<Client>` 并排队等锁的查询收到 **`LspError::ClosedBeforeSend`** 时，回到上述同一套四态选取循环（限重选 1 次，零重复请求副作用），从而同时满足 `Closing`/`CleanupFailed` 禁重入门禁与干净关闭后的自动切换！
       5. 不同 URI 在连接健康时使用不同 URI 锁，完全并发互不阻塞。
   - **`Client::begin_close(&self) -> CloseAttempt` 与 `Client::close(&self) -> Result<(), LspError>`（P2 核心修复：轮次化单飞 `ReapState` + 独立 `reaper_task`）**：
     - `CloseAttempt { round: u64, rx: watch::Receiver<Option<Result<(), String>>> }`；`ClientInner` 以同步 `reap_state: std::sync::Mutex<ReapState>` 维护单调 `next_round: u64` 与四态状态机（未确认回收前绝不丢弃 `child`）：
       - `ReapState::Open` → `begin_close()` 递增 `round = next_round; next_round += 1`，同步切为 `Closing { round, rx }` 并立即 `tokio::spawn` 独立于任何调用方取消的 `reaper_task(round)`；
       - `ReapState::Closing { round, rx }` → `begin_close()` 直接返回当前 `(round, rx.clone())`（绝不开启新一轮）；
       - `ReapState::Closed` → `begin_close()` 返回已就绪的 `Ok(())` `CloseAttempt`；
       - `ReapState::CloseFailed { last_err }` → 上轮 `child.kill().await` 失败（或 `reaper_task` 意外 panic），`child` 仍保留在 `ClientInner` 中；**仅当调用方显式触发新一轮 `begin_close()`（`Manager` 必须在提交 `CleanupFailed` 之后才调用！）**，才递增 `round` 切回 `Closing { round, rx }` 并启动新一轮独立 `reaper_task(round)` 重试 `child.kill().await`；
     - `Client::close(&self).await` 等价于 `self.begin_close().wait().await`；`reaper_task(round)` 标死连接、fail 全部 `pending`、清空 `open_docs`、中止 `read_loop`/`writer_task`，执行 `child.kill().await`（成功置 `child = None` 转 `Closed` 并广播 `Ok(())`；真实错误将 `child` 放回 `ClientInner` 转 `CloseFailed` 并广播 `Err(err)`）。
3. **`manager.rs`（冷启动失败即回收、`CloseFailed` 保权禁重入与 `shutdown()` 错误上报 + 全 UTF-8 URI）**：
   - 3 组默认语言配置 + `detect_language` + 全 UTF-8 `%HH` `path_to_uri`/`uri_to_path` + Windows `PATHEXT` 全路径 `.cmd` 启动；
   - **冷启动 `launch_task` / `coordinator_task` 隔离 + 同步零取消点创建登记 + `CloseFailed` 保权规则（P2 核心修复）**：
     - **`tracked_clients` 使用同步 `std::sync::Mutex<TrackedClients>`**（内部 `{ closed: bool, clients: Vec<Arc<Client>> }`，绝不使用 `tokio::sync::Mutex` 引入 `.await` 取消点）；
     - **`LaunchHandle` 提供纯同步零 `.await` 入口**：
       - `LaunchHandle::spawn_server(&self, cfg: &ServerConfig) -> Result<Arc<Client>, LspError>`：在单段零 `.await` 同步代码内先查 `closed` → 同步 `Client::start_server(cfg)` → 同步锁入 `tracked_clients.clients.push(...)`；
       - `LaunchHandle::track(&self, client: Arc<Client>)`：同步无 `.await` 登记入口；
     - 每个冷启动条目拆分为可 `abort()` 的 `launch_task` 与永不被 `abort()` 的 `coordinator_task`（**所有尚处于 `Starting` 阶段、登记在 `tracked_clients` 中的客户端均由 `coordinator_task` 独占回收，外部 `references` 与 `shutdown()` 仅等待 `coordinator_task` 结算，绝不直接触碰 `tracked_clients`！**）：
       - 超时或收到 `session_cancel` 时，`coordinator_task` 先同步置 `tracked_clients.closed = true`、仅 `abort()` 并 `await` `launch_task` 完全结束，随后同步取出 `tracked_clients.clients` 独占执行首轮 `client.begin_close().wait().await`：
         - **全部返回 `Ok(())`**：按 `Arc::ptr_eq` 驱逐 `state.entries[lang.id]` 并广播 `EntryState::Failed(err)` → 后续同语言查询立即允许干净重启；
         - **任一客户端返回 `Err(LspError::CloseFailed(..))`**：**绝不驱逐 `state.entries[lang.id]`、绝不允许叠加启动新进程**——将所有仍未回收成功的 `Arc<Client>` 写入 `state.entries[lang.id] = EntryState::CleanupFailed { clients, error }`（交由统一状态机接管后续重试）并广播 `CloseFailed`！
     - **同语言重启自愈规则（唯一锁内状态迁移路径）**：当会话保持开启时，若某语言处于 `EntryState::CleanupFailed { clients, .. }`，后续 `Manager::references` 与 `Manager::shutdown()` **均统一复用上述锁内 `CleanupFailed → Closing { batch_id, attempts }` 迁移**（锁内同步调 `begin_close()` 登记轮次，释锁仅等待本轮 `attempt_rx` 并按 `batch_id` 幂等提交；绝不在锁外绕开 `Closing` 状态直接调用 `client.close().await`！）：仅全部 `Ok(())` 时才移除条目并允许同语言冷启动新实例，否则保留未回收客户端于 `CleanupFailed` 并返回 `Err(LspError::CloseFailed(..))`！
     - **`Manager::shutdown(&self) -> Vec<(String, LspError)>`（错误显式交还调用方、优雅退出后重读复用轮次且支持重试）**：
       - **全局单一不变量**：除尚处于 `Starting` 阶段由 `coordinator_task` 独占回收的 `tracked_clients` 外，**已进入 `Manager` 条目表的任何客户端调用 `begin_close()` 都必须在持有 `Manager` 状态锁并核实当前条目状态的前提下登记入 `Closing { batch_id, attempts }`，绝不依据锁外过期快照直接调用 `begin_close()` 或 `close()`**；
       - 锁内原子置 `state.shutdown = true`（阻断后续任何新启动）、触发 `session_cancel.cancel()`，保持活跃条目仍在 `state.entries` 中以同步协调后台排干任务，并快照当前所有需要处理的 `lang_id` 与初始 `Ready` 客户端用于尝试优雅退出：
         - `Starting` 条目仅 `await` 其 `coordinator_task` 完成（永不 `abort()` 正在回收的任务），若其留下未回收客户端则收入 `state.unreaped` 与 `failures`；
         - **曾为 `Ready` 的条目**：先在锁外限时 `2s` 发送 `shutdown`+`exit` 尝试优雅退出；**优雅退出等待结束后，必须重新加锁读取 `state.entries[lang_id]` 的当前最新状态**：
           - 若期间已被迁移为 **`EntryState::Closing { batch_id, attempts }`** → **直接复用已登记的批次 `(batch_id, attempts)`，绝不调用 `begin_close()` 偷跑下一轮！** 释锁后共同 `await` 本批全部 `attempt_rx` 共享结果，并按 `cur.batch_id == batch_id` 幂等提交（仅将失败客户端保留）；
           - 若仍为 **`EntryState::Ready(client)`**（期间无人进入回收）→ 在**同一锁内**分配新 `batch_id`、同步调用 `client.begin_close()` 并将 `state.entries[lang_id]` 原子迁移为单元素 **`EntryState::Closing { batch_id, attempts: vec![...] }`**，释锁后 `await` 全部 `attempt_rx` 并按 `cur.batch_id == batch_id` 幂等提交；
           - 若期间已提交为 `EntryState::CleanupFailed` 或已被干净移除 → 按最新状态处理（已移除跳过；已为 `CleanupFailed` 则由下方 `CleanupFailed` 分支开启新一轮批次处理）；
         - 初始即为 **`EntryState::Closing { batch_id, attempts }`** 的条目（单元素或多元素批次统一处理）：直接 `await` 本批全部 `attempt_rx` 共享结果，按 `cur.batch_id == batch_id` 幂等提交，仅将失败客户端保留；
         - `CleanupFailed` / `unreaped` 条目在锁内分配新 `batch_id`、为未回收客户端逐一同步调用 `begin_close()` 迁移至新一轮 **`EntryState::Closing { batch_id, attempts }`** 后走同一等待与提交逻辑；
       - **全部 `Ok(())` 的条目从管理器移除；凡本批仍有客户端返回 `CloseFailed`，仅将这些失败的 `Arc<Client>` 保留在 `state.unreaped[lang_id]`（及 `CleanupFailed`）中不丢弃（已成功的客户端立即剔除），并收集 `(lang_id, err)` 作为返回值交还调用方**！调用方可再次调用 `Manager::shutdown().await` 仅针对剩余失败客户端继续重试回收直至返回空 `Vec`！

- [ ] **Step 3: 补齐全部 20 项上游测试行为 + 会话开启状态下冷启动超时/`initialize` 失败立即回收并干净重启 + 挂起 launcher（含 `spawn_server` 同步创建临界区瞬间触发 `shutdown()`/`abort()` 的“进程已创建、登记尚未完成”窗口）经 `shutdown()` 由 `coordinator_task` 100% 登记并完整回收 + 独立可重试 `reaper_task` 共享回收结果屏障（排干超时并发 `shutdown()` + 首个 `close()` 等待者被取消后 `shutdown()` 仍等到回收完成）+ **统一批次 `EntryState::Closing { batch_id, attempts }` 与多交错场景测试（① URI A 排干超时已触发单元素延迟关闭期间，同语言不同 URI B 发起 `references` 必须等待同一 `batch_id` 结算、旧进程未退出前 `launcher` 计数恒为 1；② 第 1 批 `reaper_task` 刚返回 `CloseFailed` 但 `Manager` 尚未提交 `CleanupFailed` 时新查询与 `shutdown()` 均共享第 1 批结果、零偷跑第 2 批；③ `Manager::shutdown()` 先看到 `Ready` 进入优雅退出等待，等待期间排干任务启动第 1 批 `Closing` 并刚失败未提交，验证 `shutdown()` 结束后重读条目复用第 1 批、`kill()` 仅调用 1 次、返非空 `Vec` 并在再次 `shutdown()` 时才触发第 2 批清空；④ 双客户端批量重试一成一败场景：`CleanupFailed` 持有 2 个客户端，重试时客户端 A 返回 `Ok(())`、客户端 B 返回 `CloseFailed`，验证并发 `references()` 与 `shutdown()` 共享同一 `batch_id` 结果不偷跑下一轮，管理器剔除已成功的客户端 A 且仅保留失败的客户端 B，后续重试仅对客户端 B 调用 `begin_close()` 并清空）** + `CloseFailed` 后的管理器全链路行为 + 同 URI 取消后延迟旧请求双场景（宽限内回复同连接复用 + 旧连接关闭前排入第二次查询经 `ClosedBeforeSend` 自动冷启动新实例打开 v2）与不同 URI 并发屏障 + 并发多生产者 16 MiB 预算测试，并同步更新 `docs/plans/m2-headless-agent.md` §B1/§B2/§M2.4 D1**

Run: `cargo fmt --check --all && cargo test -p arbitrate-tools --locked --test lspclient -- -q`
Expected: PASS。

- [ ] **Step 4: Plan 4 全量本地门禁验证与提交**

在仓库根目录依次执行：
```sh
cargo fmt --check --all
git diff --check
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-tools --all-targets --locked -- -D warnings
cargo test --workspace --locked -- -q
cargo test --locked --test dependency_graph -- -q
cargo test --locked --test dependency_graph --all-features -- -q
cargo clippy -p arbitrate-tools --all-targets --locked --target x86_64-pc-windows-gnu -- -D warnings
git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE assets/builtin-skills
```
并在提交推送后等待三平台原生 CI（`ubuntu-latest` 含 `cargo-deny` 与 `musl`、`macos-latest`、`windows-latest`）全绿，随后按 `AGENTS.md` 回写 `docs/MIGRATION.md` §3 与 `docs/archive/m2-plan4-tools-foundation/README.md` 并创建指向 `main` 的 PR。

---

## 行为覆盖记录（上游测试与设计锚点 → Rust 验收用例）

> 本表作为 Plan 4 签收时的唯一上游行为覆盖台账，按模块逐项映射到 Rust 测试文件与用例组（全部 178 项上游测试 + 全轮 P1/P2 系统级强化）。实施完成后逐行核销实际用例名。

### 1. `internal/permission`（53 项上游测试 + 11 项安全/补缺强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `permission_test.go`: `TestYoloAllowsEverything`, `TestBashRequiresYolo`, `TestWriteInsideCWD`, `TestWriteOutsideCWD`, `TestEditAlsoCWDGated`, `TestUnknownKind` | `crates/arbitrate-tools/tests/permission.rs`: `preference_workflow_full_matrix_and_cwd_boundaries` |
| `permission_test.go`: `TestModeAsk_*` (4 项), `TestSetMode_*` (2 项) | `crates/arbitrate-tools/tests/permission.rs`: `ask_callback_allow_deny_fail_closed_and_live_transition` |
| `permission_test.go`: `TestIsWithin_SymlinkInsideCWDPointingOutsideIsDenied`, `TestIsWithin_RelativePathUnderSymlinkedCWD`（4 子场景）+ **P1 / P2 强化**：悬空符号链接拒绝、`link/..` 先解链接再回弹、**按目标平台的 `tail` 纯普通段约束（未解析 `..` 如 `missing/../../outside/pwn.txt` 直接拒绝且全程零写入；Unix 允许文件名含 `\` 如 `foo\bar.txt` 正常读写）**、Unix 真实无写端 FIFO（`mkfifo`）经三个打开入口 `O_NONBLOCK` 瞬间拒绝不挂起、工作区内合法目录符号链接成功打开与列目录（覆盖 macOS `openat(O_DIRECTORY\|O_NOFOLLOW)` 返 `ENOTDIR`）、逐段句柄步进锚定（Unix `openat` 零全路径重开 / Windows `NtCreateFile(RootDirectory)` 零先建后删）、经由符号链接/junction 越界零文件/零目录创建断言、目录对象被 `rename` 移出工作区时写前句柄路径复核拒绝写入、准备后首次打开前替换全链拦截、`open_read_or_list_dir_verified` 安全目录浅列表（含目录替换拦截，对接 Plan 5 `read`）、`edit` 两阶段绑定（含中途 `reanchor` 与写前句柄复核）、`..foo` 合法文件放行、Windows 盘符根/junction/NT `\??\` | `crates/arbitrate-tools/tests/permission.rs`: `is_within_anchored_walk_platform_tail_fifo_dir_symlink_rename_out_and_two_phase_edit` |
| `permission_test.go`: `TestWorkflowAnalyze_*` (9 项), `TestPlan_Method`, `TestWorkflowExecute_FallsBackToPref`, `TestSetWorkflow_ResetsPreApproved` | `crates/arbitrate-tools/tests/permission.rs`: `workflow_plan_analyze_trumps_pref_and_plan_execute_fallback` |
| `permission_test.go`: `TestCheck_ConcurrentCallsRaceFree` | `crates/arbitrate-tools/tests/permission.rs`: `concurrent_check_and_mode_mutations_are_race_free` |
| `spawn_test.go`: 全部 7 项 + Rust `tighten` | `crates/arbitrate-tools/tests/permission.rs`: `spawn_and_tighten_monotonic_transitions_and_isolation` |
| `preapproved_test.go`: 全部 9 项 | `crates/arbitrate-tools/tests/permission.rs`: `pre_approved_lifecycle_and_readonly_bash_short_circuit` |
| `alwaysallow_test.go`: 全部 8 项 + `always_allow` 不绕过 `PrefDeny`/字段校验 + 等待审批期 `set_workflow`/`set_pref`/`reanchor` `generation` fail-closed | `crates/arbitrate-tools/tests/permission.rs`: `always_allow_lifecycle_generation_guard_and_concurrency` |
| `reanchor_test.go`: 全部 2 项（含 `reanchor` 清 `always_allow`） | `crates/arbitrate-tools/tests/permission.rs`: `reanchor_moves_cwd_resolve_and_relative_is_within` |
| 补缺锚点：`on_destructive` 触发时机与 panic 恢复、`Action::to_approval_request` 物理路径投影、`KindGit`/`KindMemoryRemember`/`KindSkillInstall` 拒绝文案与空名校验 | `crates/arbitrate-tools/tests/permission.rs`: `on_destructive_hook_fires_only_when_allowed_and_recovers_panic`, `memory_skill_git_validation_projection_and_denial_messages` |

### 2. `internal/askuser`（23 项上游测试 + 2 项强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `askuser_test.go`: `TestValidate_*`（7 项）+ 允许空 `AskQuestion.id` | `crates/arbitrate-tools/src/askuser.rs` (`mod tests`): `validate_question_rules` |
| `askuser_test.go`: `TestPolicy_AskRoundtrip`, `DisabledMode`, `NoCallbackRegistered`, `ConcurrentAskAndSetMode` + `ask` 委托批量回调 | `crates/arbitrate-tools/src/askuser.rs` (`mod tests`): `policy_ask_roundtrip_disabled_no_callback_and_concurrency` |
| `askbatch_test.go`: `TestValidateBatch_*`（4 项） | `crates/arbitrate-tools/src/askuser.rs` (`mod tests`): `validate_batch_range_and_indexed_errors` |
| `askbatch_test.go`: `TestAskBatch_*`（8 项）+ 单问回调报错早停 | `crates/arbitrate-tools/src/askuser.rs` (`mod tests`): `ask_batch_callback_precedence_fallback_cancel_pad_truncate` |
| 强化锚点：`Answer` 三态精确互斥校验（拒绝全空与空项） | `crates/arbitrate-tools/src/askuser.rs` (`mod tests`): `validate_answer_mutual_exclusion` |

### 3. `internal/tools` 核心与 `repeatguard`（42 项上游测试 + D11 强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `tool_test.go`: `TestAddAndLookup`（经 `meta()` 验证元信息且不暴露可执行句柄）, `TestAddDuplicatePanics`（`Err(DuplicateTool)`）, `TestWire_SortedAndDeterministic`, `TestWire_FrozenAfterFirstCall`（`Err(AlreadyFrozen)`）, `TestNames_Sorted`, `TestDispatch`, `TestDispatch_UnknownTool`, `TestDispatch_CancelledContext`（`ExecContext::with_cancel`）, `TestWire_ConcurrentReads`, `TestInterfaceContractsSurviveRegistry` + 非对象 schema 拒绝 | `crates/arbitrate-tools/tests/registry_repeatguard.rs`: `registry_register_meta_wire_freeze_dispatch_and_concurrency` |
| `tool_test.go`: `TestUnmarshalStrict_*`（4 项）, `TestMissingField`, `TestTruncateArgs`（含非对象入参拒绝与中文 UTF-8 边界安全） | `crates/arbitrate-tools/tests/registry_repeatguard.rs`: `unmarshal_strict_missing_field_and_utf8_truncate_args` |
| `whitelist_test.go`: 全部 5 项 + 冻结后 `AlreadyFrozen` | `crates/arbitrate-tools/tests/registry_repeatguard.rs`: `registry_whitelist_semantics_and_post_freeze_rejection` |
| `streaming_invariant_test.go`: `TestNoToolStreamsAndIsReadOnly` | `crates/arbitrate-tools/tests/registry_repeatguard.rs`: `registry_rejects_streaming_and_read_only_conflict` |
| D11 设计锚点：唯一受控派发 `dispatch`/`dispatch_stream` 共用 `ctx.policy()`，按 hooks 改写后最终参数执行 `plan_analyze_check`（普通与流式均断言拒绝时执行次数 == 0 且 0 次 `StreamDelta`；受委托工具经共享 `ctx.policy()` 零副作用拒检；`Skill` 分析态跳过遥测写入） | `crates/arbitrate-tools/tests/registry_repeatguard.rs`: `dispatch_and_stream_enforce_shared_policy_zero_executions_and_skill_telemetry_skip` |
| `repeatguard_test.go`: 全部 20 项（含 `Error::source()`、`permission denied:` 前缀、流式不发 `ToolDelta` 且不双计数、透传 `plan_analyze_check`、50 并发计数） | `crates/arbitrate-tools/tests/registry_repeatguard.rs`: `repeat_guard_thresholds_normalization_error_wrapping_streaming_and_concurrency` |

### 4. `internal/sandbox`（4 项上游测试 + D13 三平台强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `sandbox_darwin_test.go`: `TestProfileFor_Shape`, `TestSeatbelt_ConfinesWrites` + macOS 真实回环监听同端口 `allow_network=true` 成功 vs `allow_network=false` 失败双对照、控制字符（含 DEL）与空路径拒绝、`--` 隔离与尾斜杠剥离 | `crates/arbitrate-tools/src/sandbox/macos.rs` (`mod tests`) & `crates/arbitrate-tools/tests/sandbox_trampoline.rs` (`#[cfg(target_os = "macos")]`) |
| `sandbox_linux_test.go`: `TestLandlock_ConfinesWrites`, `TestEncodeDecodeOptions` + D13 Linux ABI ≥ V3 截断防护 & `allow_network=false` 双层 fail-closed（`UnsupportedNetworkIsolation` / `exit(127)`）& 畸形 trampoline `exit(127)` & 非目录/相对路径处理（产品 `arbitrate` 二进制入口接线与端到端验收交接 M2.4 D1 / Plan 7） | `crates/arbitrate-tools/src/sandbox.rs` (`mod tests`) & `crates/arbitrate-tools/tests/sandbox_trampoline.rs` (`#[cfg(target_os = "linux")]`) |
| D13 Windows / 其他能力矩阵：`capabilities() == {false, false}`、`!available()`、`argv() -> Err(Unavailable)` | `crates/arbitrate-tools/tests/sandbox_trampoline.rs` (`#[cfg(not(any(target_os = "macos", target_os = "linux")))]`) |

### 5. `internal/bgjob`（14 项上游测试 + 单所有者、独立退出判据与有界失败收尾强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `bgjob_test.go`: `TestRing_IncrementalRead`, `TestRing_Overflow` | `crates/arbitrate-tools/tests/bgjob.rs`: `ring_incremental_read_and_overflow_gap` |
| `bgjob_test.go`: `TestManager_LaunchAndPoll`, `TestManager_ConcurrencyCap`, `TestManager_UnknownJob` + spawn 失败不漏槽位 + **前台 `Manager::spawn_foreground -> ForegroundJob` 全生命周期持续登记与 8 KiB 头部保留（验收 ① 首次读取前短时高输出超环形缓冲容量时 `head_tail_snapshot()` 仍完整保留头 8 KiB 与尾部且 `total_bytes` 精确；② 启动成功后立即调用 `Manager::shutdown().await` 终止并回收该前台进程；③ 前台回滚失败/超时与 `shutdown()` 并发交错并在返回 `Vec` 中包含该前台进程）** + Windows 分别注入 `AssignProcessToJobObject` 失败、`ResumeThread` 失败及回滚终止/等待失败或超时（覆盖后台 `launch_process`、前台 `spawn_foreground` 与独立 `ProcessTree::spawn` 本地重试） | `crates/arbitrate-tools/tests/bgjob.rs`: `manager_launch_poll_cap_foreground_head_tail_shutdown_and_windows_rollback` |
| `bgjob_test.go`: `TestManager_Wait_Exit`, `Wait_UntilRegex`（含 `Some("")` 归一化与 `regex::bytes::Regex`）, `Wait_Timeout`（含 `Some(Duration::ZERO)` 归一化）, `Wait_CtxCancel_JobSurvives`（返 `Err(BgJobError::Cancelled(..))` 且作业存活）, `Wait_BadRegex` | `crates/arbitrate-tools/tests/bgjob.rs`: `manager_wait_exit_regex_timeout_cancel_and_bad_regex` |
| `bgjob_test.go`: `TestManager_Kill`, `Shutdown_KillsRunningOnly`, `KillVsFinish_Race`（200 次竞争）, `Concurrent`（16 并发）+ 启动期与 `shutdown()`/`kill()` 交错不提前报 `Killed` + **`CleanupFailed` 保留可观察读任务句柄并持续占槽位，仅当进程清理与全部读任务均确认退出后才释放槽位（验证进程清理完但读任务未退时仍占槽位）** + Unix 首次 reap 组长成功但探测超时转 `CleanupFailed` 后再次重试仅执行只读观察（零二次 `SIGKILL`）并在后代退出后恢复终态 + 终止失败且管道写端仍打开时 500ms 有界发布 `CleanupFailed`（不卡死） + 并发 `kill()`/`shutdown()` 串行等待 `Terminating` 结算 | `crates/arbitrate-tools/tests/bgjob.rs`: `manager_kill_startup_interleave_observable_readers_slot_retention_reaped_retry_and_races` |
| **单所有者进程树与独立后代判据设计锚点**：`process_owner_task` 独占终止与 reap（自然退出提前 EOF 与超时双分支均必清理；Unix `waitid(WNOWAIT)`+`killpg`+`waitpid`+只读 `killpg(pgid, 0) == ESRCH` 并明示非特权 `setsid`/`setpgid` 边界；Windows `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`+`CREATE_SUSPENDED` 入 Job+先 `TerminateJobObject`/`ActiveProcesses == 0` 再收管道）验收 ① 存活子+孙 `kill`/`shutdown`；② 直接子进程早退带**已关 stdio fd 的长期孙进程**（提前 EOF 分支）并用独立于管道的 `kill(grandchild_pid, 0) == ESRCH` / Job 校验后代退出；③ 孙进程占管触发读取超时后不卡死且读线程退出；④ 4 作业并发各自管道独立 EOF | `crates/arbitrate-tools/tests/bgjob.rs`: `single_owner_process_tree_independent_descendant_check_pipe_timeout_and_concurrent_eof` |

### 6. `internal/fsobserve`（22 项上游测试 + 句柄与三平台身份强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `fsobserve_test.go`: `TestCheck_NewFileIsAlwaysAllowed` 等 15 项核心矩阵 | `crates/arbitrate-tools/tests/fsobserve.rs`: `observe_elided_stale_forget_explain_and_opt_store_matrix` |
| `fsobserve_test.go`: `TestCheck_RenameOverIsDetected`（Unix `(dev, ino)` 与 Windows NTFS `GetFileInformationByHandle` `(volume_serial, file_index)` 同 size+mtime 替换；元数据无句柄/FAT 降级边界写入 §B1）, `TestCheck_InPlaceModificationStillDetected`, `TestStore_ConcurrentObserveAndCheck` | `crates/arbitrate-tools/tests/fsobserve.rs`: `rename_over_cross_platform_identity_and_concurrent_access` |
| `fsobserve_test.go`: `TestPlan_*` (4 项) + `Token::matches`/`Decision::matches_file` 统一 fail-closed + 读后登记前替换回归（`observe_token`/`note_elided_token` 保持拒写 `Stale`） | `crates/arbitrate-tools/tests/fsobserve.rs`: `plan_decision_handle_matches_and_post_read_replacement_regression` |

### 7. `internal/lspclient`（20 项上游测试 + 冷启动任务隔离与排干超时断连强化）

| 上游测试 / 设计锚点 | 目标 Rust 验收位置与用例映射 |
|---|---|
| `framing_test.go`: `TestFraming_RoundTrip`, `ToleratesExtraHeaders`, `MissingContentLength` + 8 KiB 行上限/64 头上限/64 MiB 帧上限/冲突重复头/EOF 映射 `Closed` | `crates/arbitrate-tools/tests/lspclient.rs`: `framing_roundtrip_extra_headers_missing_and_limits` |
| `client_test.go`: 全部 9 项 + `CallOptions` 区分超时与取消 + RAII `PendingGuard` + CAS+RAII 原子字节预算并发多生产者满队不超 16 MiB 且回收归零 + `close()` 显式 reap | `crates/arbitrate-tools/tests/lspclient.rs`: `client_handshake_demux_cancel_concurrent_bounded_queue_and_reap` |
| `manager_test.go`: 全部 8 项 + 并发冷启动零踩踏 + 关闭后拒启 `Closed` + 会话保持开启时冷启动超时/`initialize` 失败由不可中止的 `coordinator_task` 立即回收已创建子进程并干净重启同语言 + 挂起 launcher（含 `LaunchHandle::spawn_server` 同步创建临界区瞬间触发 `shutdown()`/`abort()` 的“进程已创建、登记尚未完成”窗口）100% 同步登记并由 `coordinator_task` 完整回收 + 独立可重试 `reaper_task` 共享回收结果屏障（排干超时并发 `shutdown()`、首个 `close()` 等待者被取消后 `shutdown()` 仍等到真实回收完成）+ **统一批次 `EntryState::Closing { batch_id, attempts }` 与多交错场景（同语言不同 URI B 共同等待本批绝不启第二个进程；第 1 批失败提交前新查询与 `shutdown()` 均共享结果零偷跑；`shutdown()` 先看到 `Ready` 优雅退出后重读复用第 1 批；双客户端批量重试一成一败时并发查询与关闭共享同一 `batch_id` 结果且管理器仅保留失败者、剔除成功者）** + `CloseFailed` 后管理器全链路（冷启动失败与排干超时双路径：保权于 `EntryState::CleanupFailed`；解除故障后 `references` 先重试回收再重启、`Manager::shutdown()` 首次返非空 `Vec` 并在重试回收后返空 `Vec`） + 同 URI 取消后延迟旧请求双场景与不同 URI 并发屏障 | `crates/arbitrate-tools/tests/lspclient.rs`: `manager_cold_start_sync_track_batch_closing_partial_retry_and_shutdown_reread` |
| 强化锚点：`path_to_uri`/`uri_to_path`（Unix + Windows 盘符/`\\?\UNC\`/`localhost`/`%3A`/中文 UTF-8 `%HH` 单趟往返）与真实子进程 `childenv`（含值内 `=`）清洗验证 | `crates/arbitrate-tools/tests/lspclient.rs`: `uri_roundtrip_cross_platform_and_childenv_sanitization` |
