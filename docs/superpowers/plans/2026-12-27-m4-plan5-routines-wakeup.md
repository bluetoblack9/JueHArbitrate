# M4 Plan 5 — 调度与执行

> 在 `arbitrate-tools` 内交付零常驻进程的时间轴调度与执行核心（`routines::{schedule, job, flock, store, run, env, gc, trigger, tick, notify, subprocess}`）及一次性唤醒工具 `tools::wakeup`（`schedule_wakeup`），以进程与通知替身完成普通任务、`goal`、`autopilot`、外部触发文件、跨进程互斥锁、GC 与唤醒生命周期的独立验收；不修改根 CLI / TUI 装配与 `D15` 27 工具白名单（留归 Plan 6 统一接线与收口）。

## 1. 基线与边界

- 前置仅需 M3 基线（见 [M4 §2](../../plans/m4-orchestration.md#2-六份执行计划)），当前评审基线为 `main @ 2d6aa02`（M4 Plan 3 已合入 PR #30 `7d1b726` + CI 缓存 PR #31 `2d6aa02`），**完全不依赖 Plan 4（`goal`/`autopilot`）代码，可与 Plan 4 并行开发**。执行前按[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14 核对 [M4 §2–§4](../../plans/m4-orchestration.md)、[迁移表](../../MIGRATION.md)、[D01/D02/D05/D08/D09/D10/D11/D15](../../DECISIONS.md)、[Schema §1/§9](../../m2-state-schema.md) 与 [CLI 审计](../../cli-source-audit.md)。
- 以本机 `UPSTREAM-REFERENCE.local.txt` 覆盖[仓库记录](../../../UPSTREAM-REFERENCE.txt)，只静态查阅本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。缺仓库、缺锁定版本或无法确认对应源码时停止并要求补齐。§3 中包路径相对上游 `internal/`，另核对 `docs/prd/archive/feature-routines.md` 与 `docs/guide-cron.md`。
- **零新增外部依赖、严格分层与零 Go**：只用 Rust 1.90（edition 2024）与现有 workspace 依赖，不引入 `chrono`/`time` 或任何 C-sys crate（遵循 `D05`）；复用 `std::fs::File::try_lock()` 跨平台文件锁、`arbitrate_state::atomic` 公开纯 `std` UTC 日历/原子写原语，以及 `arbitrate_tools::bgjob::{ProcessTree, SpawnSpec}` 跨平台进程树管理。保持 [tests/dependency_graph.rs](../../../tests/dependency_graph.rs) 允许表（`arbitrate-tools` 仅依赖 `arbitrate-core`、`arbitrate-state`、`arbitrate-deepseek`，绝不反向依赖 `agent`/`tui`/`surfaces`）。全链路禁止引入或执行 Go。产品名与路径统一为 `arbitrate` / `~/.arbitrate`（`$SEEK_HOME` 覆盖），绝不发现、读取或迁移 `~/.seek/cron/`（仅测试诱饵）。
- **Plan 5 与 Plan 6 职责划界**：
  - **归 Plan 5**：`crates/arbitrate-tools/src/routines/`（`schedule`、`job`、`flock`、`store`、`run`、`env`、`gc`、`notify` 回调槽、`subprocess`、`trigger`、`tick`）、`crates/arbitrate-tools/src/tools/wakeup.rs`（`WakeupTool` 实现与单元测试）、`docs/m2-state-schema.md` §12 回写。
  - **明确留 Plan 6**：`routinescli`（`arbitrate cron` 子命令）、`routines/{notify_darwin,notify_linux,notify_windows,webhook,feishu_bot}` 真实通知后端、根 CLI 启动自动 tick 接线、在 `tools/session.rs` 注册 `schedule_wakeup`（含 `--no-save` 不注册）并开放 `D15` 第 28 个静态工具白名单、TUI `cron` 徽章与 `session_notify_seconds`/Esc 门控、三平台调度模板及 M4 阶段收口。
  - **M4 保留名守卫保持不动**：Plan 5 期间 `crates/arbitrate-tools/src/tools/session.rs` 与 `mcptool/bridge.rs` 中的 `"schedule_wakeup"` 保留名与现有 27 工具注册集合保持不变，避免在 `arbitrate cron` 尚未接通前对外宣告可调度唤醒。

## 2. 执行任务与接口

下列路径相对仓库根，crate 内路径相对 `crates/arbitrate-tools/`。T1 实现纯 `std` UTC 调度表达式与 `Job` 模型；T2 实现跨进程 `FileLock` 与严格校验版 `Store`；T3 实现运行日志 `RunRecorder`、`env` 文件解析合并与双轴 `gc`；T4 实现通知/Webhook/Speaker 回调槽与默认子进程构造器（含防递归 `--no-cron-tick`）；T5 实现外部 `trigger` 消费与 `tick`/`run_one` 并发调度引擎；T6 实现 `WakeupTool`（含 `PlanAnalyze` / 非只读 / `--no-save` 策略收紧）；T7 同步权威 Schema 文档并收口。每项均先由 §3 写出失败的 Rust 测试，确认失败原因后再实现并运行该任务的定向测试。

### T1 调度表达式求值（纯 `std` UTC）与 `Job` 模型（`routines::{schedule, job}`）

- [x] 新增 `crates/arbitrate-tools/src/routines/mod.rs`、`schedule.rs`、`job.rs` 并在 `crates/arbitrate-tools/src/lib.rs` 导出 `pub mod routines;`。
- [x] 在 `routines::schedule` 实现零第三方时间库（`D05`）的 `Schedule` 与 `CronExpr`：
  - 常量 `MIN_SCHEDULE_SECS: i64 = 60`（`@every` 最小间隔 1 分钟）。
  - `Schedule::parse(raw: &str) -> Result<Schedule, RoutineError>`（先 `trim()`，空串返回含 `@every` / 别名 / 5 字段提示的错误）：
    - 别名：`"@hourly"`（3600s）、`"@daily"` / `"@midnight"`（86400s）、`"@weekly"`（604800s），保留规范 `raw`。
    - `"@every <duration>"`：手写 Go 风格持续时间解析器（纯 `std` 整数纳秒 `u128` 累加，避免浮点误差），支持组合单位 `ns`/`us`/`µs`/`ms`/`s`/`m`/`h` 与十进制小数（如 `1.5m` = 90s、`2h30m` = 9000s、`1ns`/`100ms`/`59s`）；拒绝负数、零、空串、未知单位及溢出；先校验总时长 `< 60s` 时返回明确含 `"minimum is 1m0s"` 的错误（对齐上游 `TestParseSchedule_BelowMinimumRejected`）；对 `>= 60s` 且含非零亚秒余数（`total_ns % 1_000_000_000 != 0`，如 `@every 1m500ms`）显式报错（持久化 `next_run_at` 为整秒 `i64`，拒绝亚秒漂移），否则存整秒 `every_secs: i64`。
    - 五字段 cron 表达式（无前导 `@` 且按 `split_whitespace()` 拆分为严格 5 段：`minute(0..=59) hour(0..=23) day_of_month(1..=31) month(1..=12) day_of_week(0..=6)`；无前导 `@` 且字段数 `> 1` 但 `!= 5` 直接报 5 字段数错误，兼容多空格/制表符分隔）：支持 `*`、`*/N`（`N > 0`、拒绝 `*/*`/`*/`/溢出）、`N-M`（`lo <= hi`）、`N-M/S`（`S > 0`）、逗号列表，以及 3 字母英文缩写（不区分大小写：月 `jan..dec`，星期 `sun=0..sat=6`）；名称区间严格对齐上游 `schedule.go:230-235`（`lo > hi` 时交换 `lo, hi` 再填位图）。星期严格限定 `0..=6`（拒绝 `7`）。
  - `Schedule::next(&self, after_unix_secs: i64) -> Option<i64>`：
    - `@every`/别名：返回 `after_unix_secs.checked_add(every_secs)`（严格大于 `after`）。
    - 五字段 cron：严格按 **UTC** 求值，起点为 `after_unix_secs - after_unix_secs.rem_euclid(60) + 60`（向后对齐到下一整分钟，保证 strictly after），复用 `arbitrate_state::atomic::civil_from_unix_secs` 并按 `(days + 4).rem_euclid(7)` 计算星期（1970-01-01 为周四 = 4，`0 = Sun .. 6 = Sat`），逐分钟前扫（上限 `366 * 24 * 60 * 4` 分钟 ≈ 4 年，无命中返回 `None`）。**`day_of_month` 与 `day_of_week` 取逻辑与（`&&`）**，与上游 `schedule.go:match` 一致。
  - `Schedule::is_zero(&self) -> bool`、`Schedule::raw(&self) -> &str`、`Schedule::every_secs(&self) -> Option<i64>`，以及 `format_go_duration_secs(secs: i64) -> String`（`3600 -> "1h0m0s"`、`300 -> "5m0s"`、`90 -> "1m30s"`、`60 -> "1m0s"`，供 `WakeupTool` 与 `Schedule::parse` 往返一致）。
- [x] 在 `routines::job` 定义状态、通知策略、`Job` 结构体与校验函数：
  - 状态枚举（小写蛇形 JSON 序列化稳定）：`Status::Scheduled ("scheduled")`、`Completed ("completed")`、`Failed ("failed")`、`Killed ("killed")`。
  - 通知策略枚举：`NotifyPolicy::Always ("always")`、`OnFailure ("on_failure")`、`Never ("never")`，`validate_notify(s: &str)` 接受空串（默认 `Always`）及三值，其余报错。
  - 名称校验 `validate_name(name: &str) -> Result<(), RoutineError>`：严格匹配 `^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`（纯 ASCII 字节判定，拒绝空串、路径分隔符与 `..`，确保 `runs/<name>.lock` 路径安全）。
  - `Job` 与 Rust 自有持久化 `schema_version = 1` + `i64` UTC Unix 秒（遵循 `D01`/`D05`）：
    - 线字段：`schema_version: u32`（固定 `1`，必填校验）、`name: String`、`schedule: String`（序列化为 `schedule.raw()`，反序列化经 `Schedule::parse` 校验）、`prompt: String`、`project_root: String`（空省略）、`created_at: i64`、`next_run_at: Option<i64>`（`None` 省略）、`last_run_at: Option<i64>`（`None` 省略）、`last_run_id: String`、`last_status: Status`、`last_error: String`、`max_runs: u32`、`run_count: u32`、`yolo: bool`、`notify: NotifyPolicy`、`autopilot: bool`、`goal: bool`。

### T2 跨进程文件锁 `FileLock` 与持久化 `Store`（`routines::{flock, store}`）

- [x] 在 `crates/arbitrate-tools/src/routines/flock.rs` 实现基于 Rust 1.90 标准库 `std::fs::File::try_lock()` / `lock()` 的跨进程文件锁 `FileLock`：
  - `FileLock::try_lock(path: &Path) -> Result<Option<FileLock>, io::Error>`（非阻塞）与 `pub(crate) fn lock_blocking(path: &Path) -> Result<FileLock, io::Error>`（供 `Store` 写序列化使用）：
    - 懒创建父目录（复用 `arbitrate_state::atomic::ensure_dir_0700`）；
    - 以私有普通文件方式打开或创建锁文件（不截断、不随释放删除，遵循 `D08` 常驻 inode 契约；Unix 使用 `OpenOptionsExt::custom_flags(libc::O_NOFOLLOW)` 并经 `fstat`/metadata 校验 `is_file()` 拒符号链接/目录/FIFO，设置 `0600`；Windows 使用纯 `std` `std::os::windows::fs::OpenOptionsExt::custom_flags(0x0020_0000 /* FILE_FLAG_OPEN_REPARSE_POINT */)` 打开，并通过 `MetadataExt::file_attributes() & 0x0400 /* FILE_ATTRIBUTE_REPARSE_POINT */ == 0` 与 `is_file()` 校验拒绝重解析点与目录，零新增 `windows-sys` 依赖；绝不引用 `arbitrate_state` 私有的 `fs_atomic`）；
    - `try_lock` 调用 `file.try_lock()`：`Ok(())` 返回 `Ok(Some(FileLock { file: Some(file) }))`；`Err(TryLockError::WouldBlock)` 立即关闭句柄返回 `Ok(None)`；`Err(TryLockError::Error(e))` 返回 `Err(e)`。
  - `FileLock::unlock(mut self) -> io::Result<()>` 与 `Drop` 实现：幂等释放（先 `file.unlock()` 再关闭句柄），重复释放安全无错。
- [x] 在 `crates/arbitrate-tools/src/routines/store.rs` 实现 `Store`：
  - 构造：`Store::new(path: PathBuf)`（生产对应 `Paths::cron_jobs()`）与 `Store::with_clock(path, clock)`（测试注入固定时钟 `Arc<dyn Fn() -> i64 + Send + Sync>`）。
  - **并发与原子写保护**：内部持有进程内 `RwLock<()>`：写路径（`create`/`delete`/`mark_run`）先取进程内写锁再获取常驻相邻跨进程阻塞锁 `<jobs_path>.lock`（`FileLock::lock_blocking`），读-改-写通过 `arbitrate_state::atomic::write_atomic_0600`（同目录唯一 tmp + `sync_all` + `rename`，权限 `0600` / 目录 `0700`，已内置 Windows 共享冲突短退避重试）原子发布；读路径（`list`/`get`）取进程内读锁，当 `jobs.jsonl` 与 `<jobs_path>.lock` 均已存在时以只读非跟随句柄（绝不 `create(true)`，Unix `O_NOFOLLOW` / Windows 重解析点校验）持 `File::lock_shared()` 读取（`jobs.jsonl` 或 `.lock` 不存在时绝不创建任何文件/目录，严守 `D10` 零写盘）。
  - **严格损坏与版本报错（相对上游 `store.go:loadLocked` 的有意加固，见 M4 §3.4 / `D09`）**：
    - `jobs.jsonl` 不存在时 `list()` 返回 `Ok(vec![])`（零创建目录/文件，遵守 `D10`）；
    - 跳过纯空白行；任一非空行 JSON 损坏、缺少 `schema_version`、`schema_version != 1`、非法 `name`/`notify`/`schedule` 或重复 `name` 均**直接返回 `StoreError::Corrupt { line, reason }`**，绝不静默跳过并在下次保存时丢弃任务。
  - 方法语义：
    - `list() -> Result<Vec<Job>, StoreError>`：按 `name` 字典序升序返回。
    - `get(name) -> Result<Job, StoreError>`：校验名称，缺失返 `StoreError::NotFound`。
    - `create(job, CreateOptions { force }) -> Result<Job, StoreError>`：校验 `name`、`notify`、`!schedule.is_zero()`、`!prompt.is_empty()`；默认补齐 `created_at = now`（若 `== 0`）、`next_run_at = Some(schedule.next(now)...)`（若为 `None`，**保留调用方显式钉死的 `Some(ts)` 供 `schedule_wakeup` 使用**）、`last_status = Scheduled`、`notify = Always`；重名且 `!force` 返回 `StoreError::AlreadyExists`；`force == true` 覆盖定义并**采用新的 `next_run_at`（入参显式值或按新 `schedule.next(now)` 重算，不保留旧周期的 `next_run_at`）**，同时**保留历史 `created_at`/`run_count`/`last_run_at`/`last_run_id`/`last_status`（非空时）/`last_error`**（严格对齐 `store.go:180-215`）。
    - `delete(name) -> Result<(), StoreError>`：校验名称，缺失返 `StoreError::NotFound`。
    - `mark_run(name, run_id, status, err_msg, ran_at) -> Result<MarkRunOutcome, StoreError>`：缺失返 `StoreError::NotFound`；递增 `run_count`、更新 `last_run_at = Some(ran_at)`/`last_run_id`/`last_status`/`last_error`、将 `next_run_at` 推进至 `schedule.next(ran_at)`；当 `max_runs > 0 && run_count >= max_runs` 时**自动从 `jobs.jsonl` 删除该任务**并返回 `MarkRunOutcome::Deleted`（否则返回 `MarkRunOutcome::Updated(job)`）。

### T3 运行记录器 `RunRecorder`、环境文件 `env` 与双轴清理 `gc`（`routines::{run, env, gc}`）

- [x] 在 `crates/arbitrate-tools/src/routines/run.rs` 实现 `new_run_id` 与 `RunRecorder`：
  - `new_run_id(now_unix_secs: i64) -> String`：复用 `arbitrate_state::atomic::{format_compact_utc, random_bytes_8}` 生成 `YYYYMMDD-HHMMSS-<16 小写 hex>`（64-bit 熵，与 `session`/`subagent` ID 一致；随机源极端失败时回退进程内原子计数器 + 纳秒混洗 hex，确保同秒高频不碰撞）。
  - `RunRecorder::create(runs_dir, run_id, job_name, project_root, command, yolo, started_at) -> Result<Self, io::Error>`（及 `with_clock` 变体供测试钉死事件 `ts`）：
    - 校验 `run_id` / `job_name` 非空；调用 `ensure_dir_0700(runs_dir)` 懒建目录；以 `create_new(true)` 独占创建 `<runs_dir>/<run_id>.jsonl` 并设 `0600`（`set_file_mode_0600`，已存在必报错）；
    - 首行写入 Rust 自有 `schema_version = 1` 头记录：`{ schema_version: 1, run_id, job_name, started_at: i64, project_root?, command: Vec<String>, yolo? }`；首行写失败时关闭并删除残文件。
  - 并发安全事件追加（内部 `Mutex<Option<File>>`，每事件单行 JSON + `\n` + `flush`，`ts: i64` UTC Unix 秒）：
    - `write_stdout(&self, data: &str)` → `{ event: "stdout", ts, data }`
    - `write_stderr(&self, data: &str)` → `{ event: "stderr", ts, data }`
    - `write_completed(&self, exit_code: i32, duration_ms: u64, summary: &str)` → `{ event: "completed", ts, exit_code, duration_ms, summary }`
    - `write_failed(&self, exit_code: i32, duration_ms: u64, error: &str)` → `{ event: "failed", ts, exit_code, duration_ms, error }`
    - `write_killed(&self, reason: &str, duration_ms: u64)` → `{ event: "killed", ts, reason, duration_ms }`
    - `close(&self) -> io::Result<()>` 幂等关闭（已关闭时写方法返回明确错误或无副作用且绝不 panic）。
- [x] 在 `crates/arbitrate-tools/src/routines/env.rs` 实现外部 `cron/env` 解析与跨平台去重合并（公开外部文件契约，不套 `schema_version`）：
  - `load_env_file(path: &Path) -> Result<Option<BTreeMap<String, String>>, EnvError>`：
    - 缺失返回 `Ok(None)`（opt-in，无告警）；路径为目录或不可读返回 `Err`；
    - 逐行忽略空行与 `#` 注释行（`trim()` 后判断）；无 `=` 或 `trim(key)` 为空报错（附路径与行号）；
    - 值按首尾成对单引号或双引号剥离外层引号（不成对保留字面值，不做 shell 转义，允许空值 `KEY=` 与值内含 `=`）；重复 key 后者覆盖前者。
  - `merge_env(base: &[(String, String)], overlay: Option<&BTreeMap<String, String>>) -> Vec<(String, String)>`：
    - 不修改 `base`；`overlay` 为空或 `None` 时返回 `base` 副本；
    - 存在 `overlay` 时，先从 `base` 过滤掉与 `overlay` 冲突的旧键（Unix 按精确键名匹配，Windows 按 ASCII 大小写不敏感匹配，避免 Windows `CreateProcessW` 重复键歧义），再按 `BTreeMap` 字典序追加 `overlay` 条目，保证全平台严格 **last-wins、零重复键、字节序确定**。
- [x] 在 `crates/arbitrate-tools/src/routines/gc.rs` 实现双轴清理 `gc_runs` 与 `gc_malformed_triggers`：
  - 默认常量：`DEFAULT_RUNS_KEEP_RECENT = 100`、`DEFAULT_RUNS_MAX_AGE_SECS = 30 * 86_400`、`DEFAULT_MALFORMED_KEEP_RECENT = 20`、`DEFAULT_MALFORMED_MAX_AGE_SECS = 14 * 86_400`。
  - 选项使用显式枚举 `RetentionAxis<T> { Default, Disabled, Limit(T) }` 消除 `0/-1` 魔数歧义；`dir` 为空路径报错。
  - 仅扫描普通文件（经 `DirEntry::file_type()` 确认 `is_file()`，跳过子目录如 `.malformed/` 与符号链接）且严格匹配后缀（`gc_runs` 仅删 `.jsonl`，**绝不触碰同目录 `<job>.lock`**；`gc_malformed_triggers` 仅删 `.json`）。
  - 按 `mtime` 降序排列，同秒 `mtime` 按文件名降序打破平局；满足「索引 `>= keep_recent` **或** `mtime < now - max_age`」即删除（两轴可独立禁用，均禁用时零删除）；目标目录不存在返回 `Ok(0)`；单文件 `NotFound` 竞态静默忽略，其余删除错误汇总收集且不中断其余文件清理。

### T4 通知/Webhook/Speaker 回调槽与子进程构建器（`routines::{notify, subprocess}`）

- [x] 在 `crates/arbitrate-tools/src/routines/notify.rs` 定义解耦回调接口（真实平台弹窗/Webhook/飞书/TTS 实现归 Plan 6 / M5，保持 `arbitrate-tools` 无 UI 与 TTS 依赖）：
  - `Notifier = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>`（`(title, body)`，best-effort）；
  - `WebhookDispatcher = Arc<dyn Fn(&str, &str, &str) + Send + Sync>`（`(event, title, body)`，事件名 `"cron.completed"` / `"cron.failed"` / `"cron.killed"` / `"trigger.completed"` / `"trigger.failed"` / `"trigger.killed"`，独立于 `Job.notify`）；
  - `SpeakerDispatcher = Arc<dyn Fn(&str, &str, &str) + Send + Sync>`（同签名，独立于 `Job.notify`，供 Plan 6 装配与 M5 `controlplane::Speaker` 接入）；
  - `should_notify(policy: NotifyPolicy, status: Status) -> bool`：`Always` 全发、`OnFailure` 仅 `status != Completed`、`Never` 不发；提供 `noop_notifier`；
  - 辅助 `dispatch_terminal_notifications(...)` 在 `spawn_blocking` 中同步执行并等待全部回调结束（防短命 `cron tick` 退出丢通知），每路回调单独用 `std::panic::catch_unwind` 隔离并记录诊断，互不干扰且永不回滚已提交的 `mark_run`。
- [x] 在 `crates/arbitrate-tools/src/routines/subprocess.rs` 定义子进程构造契约（复用 `crate::bgjob::SpawnSpec`）与默认构建器：
  - `SubprocessFn = Arc<dyn Fn(&Job, &str) -> Result<SpawnSpec, String> + Send + Sync>`（测试直接注入脚本/Rust 替身命令，零依赖真实 `arbitrate` 二进制）。
  - `default_subprocess_spec(bin: &Path, env_overlay_path: &Path, base_env: &[(String, String)], job: &Job) -> Result<SpawnSpec, String>`：
    - 三种入口精确参数映射（优先级 `autopilot > goal > plain`），**全部显式透传 `--no-cron-tick` 阻断自动 tick 递归（见 M4 §3.4）**：
      1. `job.autopilot == true`：`["--no-cron-tick", "autopilot", "run", job.prompt]`（`--no-cron-tick` 置于位置入口 `autopilot` 之前，符合 `src/cli/args.rs` 前置全局 flag 契约）；
      2. `job.goal == true`：`["--no-cron-tick", "goal", "run", job.prompt]`；
      3. 普通任务：`["-p", job.prompt, "--no-save", "--no-cron-tick"]` +（当 `job.yolo` 为 `true` 时追加 `"--yolo"`）。
    - `cwd`：非空 `job.project_root` 转为 `Some(PathBuf::from(&job.project_root))`。
    - `env`：读取 `env_overlay_path`（缺失非致命，解析/权限错误致命返回 `Err`），经 `merge_env(base_env, overlay.as_ref())` 生成显式 `Some(env)`（**有意不经 `core::childenv` 清洗**，确保 OS 调度器下由 `cron/env` 注入的 API key 完整送达受控子 `arbitrate` 进程）。

### T5 外部触发文件 `trigger` 与调度执行引擎 `tick` / `run_one`（`routines::{trigger, tick}`）

- [x] 在 `crates/arbitrate-tools/src/routines/trigger.rs` 实现外部 JSON 触发收件箱处理（公开外部文件契约，不强加 `schema_version`）：
  - `Trigger` 结构体严格按上游 `trigger.go` 实际字段：`trigger_id: String`、`prompt: String`、`created_at: Option<String>`、`project_root: Option<String>`、`ttl_minutes: u64`（0 = 无 TTL）。
  - 纯 `std` `parse_rfc3339_to_unix_secs(s: &str) -> Result<i64, String>`：完整支持 `YYYY-MM-DD[T|t| ]HH:MM:SS[.fraction](Z|z|+HH:MM|-HH:MM)`，校验合法公历月日（含闰年）并换算为 UTC `i64` Unix 秒；`created_at` 为 `None` 或空串时跳过 TTL 校验；非空但格式非法时将触发文件移入 `.malformed/`。
  - 静置期常量 `TRIGGER_MTIME_QUIET_SECS = 1`（基于 `SystemTime` 对比 `now`：`mtime > now`（时钟回拨/未来时间戳）或 `now - mtime < 1s` 均静默跳过不告警、绝不因时间差反转报错或 panic，防半写竞争）。
  - `process_triggers(...)`：
    - `triggers/` 目录不存在返 `Ok(0)`；跳过子目录（含 `.malformed/`）、符号链接/非常规文件（经 `DirEntry::file_type()` 仅处理 `is_file()`）与非 `.json` 后缀文件；剩余合法 `.json` 文件按文件名升序确定性遍历；
    - JSON 解析失败、缺 `trigger_id`/`prompt` 或 `created_at` 非法 → `quarantine` 移入 `triggers/.malformed/<basename>`（归档失败记诊断，不中断其余文件）且计为未派发；
    - `ttl_minutes > 0` 且 `created_at` 合法且 `now > created_at_secs + (ttl_minutes as i64) * 60` → 删除文件、记过期告警、计为未派发；
    - 合法未过期 → 构造内存临时 `Job { name: format!("trigger-{}", sanitize_display_id(&trig.trigger_id)), prompt, project_root, yolo: true, notify: NotifyPolicy::Always, .. }`（**永不写入 `jobs.jsonl`**；`sanitize_display_id` 将换行/控制字符替换为空格防标题/日志注入）；使用共享进程树执行器运行并受 `run_timeout` 与 `cancel` 约束（超时记 `Killed("timeout")`、取消记 `Killed("canceled")`、退出 0 记 `Completed`、其余记 `Failed`），写 `<runs_dir>/<run_id>.jsonl`；消费后**无论构造/建日志/启动/运行成败均删除原触发文件**（防重复触发）；其中 `subFn` / `RunRecorder::create` / `ProcessTree::spawn` 失败记诊断且返回未派发（不计入 `triggers_dispatched`，严格对齐 `trigger.go:165-187`），仅成功启动运行的触发计入 `triggers_dispatched`；
    - 终态通知：标题 `arbitrate trigger: <id> (<status>)`，依次触发 `notifier`、`webhook("trigger.<status>", ...)`、`speaker("trigger.<status>", ...)`（后两者独立于 `Job.notify`）；单条触发异常隔离。
- [x] 在 `crates/arbitrate-tools/src/routines/tick.rs` 实现 `TickOptions`、`TickResult`、`tick(...)` 与 `run_one(...)`：
  - 常量 `DEFAULT_RUN_TIMEOUT = Duration::from_secs(30 * 60)`（30 分钟）、`SUMMARY_HEAD_BYTES = 1024`（stdout 摘要截断严格按合法 UTF-8 字符边界截取，绝不劈裂多字节字符）。
  - **共享跨平台进程树执行器（镜像 `bgjob/capture.rs` 已验证模式）**：
    - 将 `crates/arbitrate-tools/src/bgjob/proc_{unix,windows,other}.rs` 中的 `PipeReader::consume` 可见性从 `pub(super)` 放宽至 `pub(crate)`（不改变对外公共 API）；启动前校验 `program`/`args`/`env` 不含 `\0` 字节；
    - 调用 `crate::bgjob::ProcessTree::spawn(&spec)`；若返回 `Err(SpawnError { message, uncleaned: Some(mut tree) })`，必须对 `uncleaned` 执行有界 `timeout(CLEANUP_BUDGET, tree.terminate_and_verify_reap())` 清理后再返回失败（防 Windows 挂起态回滚泄漏）；
    - 使用 `tokio::select! { biased; ... }` 优先响应 `cancel` 与 `run_timeout`，正常路径并发驱动 `wait_leader_exit()` 与 stdout/stderr `PipeReader::consume`（防止子进程输出撑满 OS 管道缓冲死锁）；每块输出在跨读块缓冲末尾 1–3 字节不完整 UTF-8 序列后写入 `RunRecorder`（流结束时对剩余非法字节经 `from_utf8_lossy` 刷出不静默丢弃），stdout 首 1024 字节按合法 UTF-8 字符边界累积摘要；
    - 退出、超时或取消后统一经 `tokio::join!` 执行有界 `timeout(CLEANUP_BUDGET, tree.terminate_and_verify_reap())` 与有界 `timeout(POST_KILL_PIPE_DRAIN_GRACE, remaining_pipes)`（防脱离进程组的孙进程持有管道写端导致 `tick` 永久挂起）；
    - 所有阻塞磁盘写操作（`RunRecorder` 写入与 `store.mark_run`）经 `spawn_blocking`（或独立受控阻塞写通道）执行，不在并发 `JoinSet` 中阻塞 Tokio worker 线程。
  - `tick(store, opts, cancel) -> Result<TickResult, RoutineError>` 严格执行 6 步流程：
    1. 非阻塞获取全局 `<cron_dir>/tick.lock`（`FileLock::try_lock`）：若被占用，直接返回 `Ok(TickResult { skipped: true, .. })`；
    2. 持有 `tick.lock` 下调用 `store.list()`，筛出所有到期任务：**`job.next_run_at.is_none_or(|t| t <= now)`**（严格对齐上游 `tick.go:283` `NextRun.IsZero() || !NextRun.After(now)`）；
    3. 对到期任务通过 `tokio::task::JoinSet` **并发**执行 `run_job_locked`（每任务独立尝试非阻塞单任务锁 `<runs_dir>/<job.name>.lock`；锁被占用静默跳过且**不调用 `mark_run`**、不消耗 `max_runs`），等待全部任务完成；
    4. **即使无到期任务也必须执行**（但若 `cancel.is_cancelled()` 已置位则跳过派发新触发，避免取消后拉起新子进程）：调用 `process_triggers` 排空 `triggers/` 收件箱；
    5. **持有 `tick.lock` 下执行 GC**（若未取消则执行）：先后调用 `gc_runs` 与 `gc_malformed_triggers`（单步错误仅记诊断不使 tick 失败），累加 `gc_removed`；
    6. 释放 `tick.lock`；若 `cancel.is_cancelled()` 返回 `Err(RoutineError::Cancelled { partial: res })`，否则返回 `Ok(res)`。
  - `run_one(store, name, opts, cancel) -> Result<RunOneOutcome, RoutineError>`：用于手动触发指定任务（不取 `tick.lock`，仅取该任务的单任务锁 `<runs_dir>/<name>.lock`，支持与其他任务的 `tick` 并行但互斥同任务重入）；校验名称与存在性（缺失返 `NotFound`）；返回 `RunOneOutcome::{SkippedLockHeld, Ran { run_id, status }}`。
  - **单任务计次与事件分发顺序（严格遵循 M4 §3.4）**：
    - 拿到单任务锁后，构造子进程失败、`RunRecorder::create` 失败或 `ProcessTree::spawn` 失败时，**仍调用 `store.mark_run(..., Status::Failed, err, ran_at)`**（`max_runs = 1` 一次性任务在失败/超时/取消时均消耗唯一一次机会并自动移除；仅单任务锁冲突跳过时不调用 `mark_run`）。
    - 终态分类：超时 → `Killed("timeout")`；父取消 → `Killed("canceled")`；退出码 0 → `Completed`（摘要取 stdout 头部 ≤1024 字节合法 UTF-8 去尾换行，空则回退 `"completed in <dur>"`）；其余 → `Failed`。
    - **先 `store.mark_run`，后分发通知**：标题 `arbitrate cron: <job.name> (<status>)`；经 `dispatch_terminal_notifications` 依次触发 `notifier`（受 `should_notify(job.notify, status)` 门控）、`webhook("cron.<status>", ...)` 与 `speaker("cron.<status>", ...)`（后两者独立于 `Job.notify`）。

### T6 一次性唤醒工具 `schedule_wakeup` 实现与策略收紧（`tools::wakeup`）

- [x] 新增 `crates/arbitrate-tools/src/tools/wakeup.rs` 并在 `crates/arbitrate-tools/src/tools/mod.rs` 导出 `pub mod wakeup;`（暂不在 `tools/session.rs` 注册，留 Plan 6 开放至第 28 个静态工具）：
  - 常量与静态冻结 schema（`&'static str`，满足 `D03` 前缀缓存字节常量纪律）：
    - 工具名 `"schedule_wakeup"`；
    - 提示文案品牌适配为 `arbitrate -p`（保留 `[schedule: waking at <iso8601>]` 与 `[schedule: failed reason=<X>]` 协议前缀）；
    - `MIN_DELAY_SECONDS: i64 = 60`、`MAX_DELAY_SECONDS: i64 = 86_400`、`MAX_PROMPT_BYTES: usize = 32 * 1024`；
    - `SCHEMA`：`properties: { delay_seconds (integer, 60..=86400), prompt (string) }`、`required: ["delay_seconds", "prompt"]`、`additionalProperties: false`。
  - 参数结构 `Args`：`#[serde(default)] delay_seconds: i64` 与 `#[serde(default)] prompt: String`，配合 `crate::registry::unmarshal_strict`（拒绝未知字段，同时让缺省/`0` 进入 `MissingField` 分支、让负数如 `-10` 与 `1..=59` 进入 `delay_too_short` wire 失败分支，严格对齐 `wakeup.go` 与 `wakeup_test.go`）。
  - 构造器 `WakeupTool::new(store: Arc<Store>) -> Self`（Rust 类型系统在编译期杜绝 `nil` store，替代上游 `TestNew_PanicsOnNilStore` 的运行期 panic）及 `with_clock(self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self`。
  - **相对上游的有意安全/并发收紧（遵循 M4 §3.1/§3.4 与 `D10`/`D11`）**：
    1. `is_read_only(&self) -> bool { false }`（上游设 `ReadOnly() == true`；Rust 显式收紧为非只读串行执行，避免与写 `jobs.jsonl` 的磁盘副作用混淆及与分析态语义冲突）；
    2. 显式覆写 `plan_analyze_check(&self, _raw_args: &str) -> PlanAnalyzeDecision` 返回 `PlanAnalyzeDecision::Deny { reason: "plan mode: schedule_wakeup is not allowed".into(), hint: Some("produce a plan in your response instead".into()) }`，并在 `execute` 入口复核 `ctx.workflow() == Workflow::PlanAnalyze` 返回 `Err(ToolError::PermissionDenied(...))`；
    3. **`--no-save` 边界固化**：Plan 5 固化 `Store::list` 缺文件零创建与 `WakeupTool` 在 `PlanAnalyze` / 参数失败时对空目录和已有 `jobs.jsonl` 两种基线零写盘；宿主在 `--no-save` 下不注册 `schedule_wakeup` 的完整 CLI 门禁由 Plan 6 装配并验收。
  - `execute` 严格校验序：
    1. `ctx.is_cancelled()` → `Err(ToolError::Cancelled(...))`；
    2. `ctx.workflow() == Workflow::PlanAnalyze` → `Err(ToolError::PermissionDenied(...))`；
    3. `unmarshal_strict("schedule_wakeup", raw_args, &["delay_seconds", "prompt"])`（未知字段返回 `Err(ToolError::InvalidArgs)`）；
    4. `args.prompt.is_empty()` → `missing_field(..., "prompt", ...)`（`Err(ToolError::InvalidArgs)`）；
    5. `args.delay_seconds == 0` → `missing_field(..., "delay_seconds", ...)`（`Err(ToolError::InvalidArgs)`）；
    6. `args.delay_seconds < MIN_DELAY_SECONDS` → `Ok("[schedule: failed reason=delay_too_short] ...")`；
    7. `args.delay_seconds > MAX_DELAY_SECONDS` → `Ok("[schedule: failed reason=delay_too_long] ...")`（提示含 `24h`）；
    8. `args.prompt.len() > MAX_PROMPT_BYTES` → `Ok("[schedule: failed reason=prompt_too_long] ...")`；
    9. 按注入时钟 `now` 构造 `sched_raw = format!("@every {}", format_go_duration_secs(args.delay_seconds))` → `Schedule::parse`、`name = format!("wakeup-{}", new_run_id(now))`、`next_run_at = Some(now + args.delay_seconds)`、`max_runs = 1`、`yolo = true`、`notify = NotifyPolicy::Always`、`last_status = Status::Scheduled`，经 `tokio::task::spawn_blocking` 调用 `store.create(job, CreateOptions { force: false })`；
    10. 存储错误返回 `Ok("[schedule: failed reason=store_error] ...")`；成功返回 `Ok(format!("[schedule: waking at {}] (job {name})", format_rfc3339_utc(next_run)))`。

### T7 权威文档同步与收口

- [ ] 实施完成后，在同一 PR 同步回写：
  - `docs/m2-state-schema.md` 新增 **§12 定时调度与运行记录（M4 Plan 5）**（记录 `jobs.jsonl` 与 `runs/<run_id>.jsonl` 的 `schema_version = 1` + `i64` UTC + `0600`/`0700` 契约、`jobs.jsonl` 损坏/未知版本硬报错、`jobs.jsonl.lock`/`tick.lock`/`runs/<name>.lock` 三类常驻锁职责、`triggers/<id>.json`（完整 RFC3339 `created_at`）与 `cron/env` 公开外部文件无 `schema_version` 契约，以及 `schedule_wakeup` 的非只读/`PlanAnalyze` 拒绝与 `--no-save` 边界）；
  - `docs/plans/m4-orchestration.md` §3.4（如有接口签名微调同步回写）；
  - 三平台 CI 全绿后更新 `docs/MIGRATION.md` §3.3 Plan 5 状态并编写 `docs/archive/m4-plan5-routines-wakeup/README.md`。

## 3. 行为覆盖记录

上游测试名为静态追溯锚点（锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`）。下表 Rust 列为实施时必须覆盖的场景；完成后将最后一列回填为实际用例路径、运行平台与结果或已批准偏差。全部测试使用固定时钟、临时目录与跨平台进程/通知替身，零 Go 依赖。

| 本地 Seek 源码或同包测试 | 任务与 Rust 验收场景 | 实施证据 |
| --- | --- | --- |
| `routines/schedule_test.go`（25 项：`HappyAliases`、`EveryWithGoDuration`、`BelowMinimumRejected`、`EmptyAndWhitespace`、`FiveFieldCronGivesUsefulHint`、`UnknownFormat`、`Next_*`、`IsZero`、`ParseCron_*`、`CronNext_*` 含跨时/跨月/跨年/工作日/逗号/步长/字段序） | T1，`crates/arbitrate-tools/tests/routines_schedule.rs` 覆盖别名（`@hourly`/`@daily`/`@midnight`/`@weekly`）、`@every` 组合/小数时长（含 `1.5m` = 90s）、`< 60s`（`1ns`/`100ms`/`30s`/`59s` 含 `"minimum is"` 提示）与 `>= 60s` 非整秒亚秒余数拒绝、5 字段 cron 位图与 3 字母月/周缩写（含 `lo > hi` 交换）、纯 `std` UTC `next()` 严格大于 `after`、跨小时/跨月/闰年 2 月 29 日/跨年、`DOM && DOW` 逻辑与及 `DOW 0–6`（拒绝 `7`） | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_schedule.rs`（10 passed, 0 failed） |
| `routines/store_test.go`（19 项：`Job_RoundTripJSON`、`UnmarshalBadSchedule`、`ValidateName`、`ValidateNotify`、`ListOnMissingFile`、`CreateAndList`、`DuplicateRequiresForce`、`ForceOverwritesPreservingHistory`、`Get`/`Delete`、`MarkRun*` 自动删除 `MaxRuns`、`AtomicRewrite`、`SortedByName`、`ConcurrentCreateInProcess`；**`MalformedLineSkipped` 按 M4 §3.4 有意加固为硬报错；`NilSafe` 由 Rust 非空引用类型系统保障**） | T2，`crates/arbitrate-tools/tests/routines_store.rs` 覆盖 `schema_version = 1` + `i64` UTC 往返、坏 schedule/缺失或未知 `schema_version`/损坏 JSONL 行/重复 `name` 硬报错（**已批准加固偏差：保护 `jobs.jsonl` 重写不丢任务**）、缺失文件返回空且不建目录或 `.lock`、`ValidateName` 路径穿越拒收、`Create` 重名与 `force` 采用新周期 `next_run_at` 同时保留历史统计、`MarkRun` 推进 `next_run_at` 与到达 `max_runs` 自动删除、进程内 `RwLock` 与跨进程 `jobs.jsonl.lock` 读写并发互斥及 `0600` 原子替换 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_store.rs`（6 passed, 0 failed；含已批准加固偏差） |
| `routines/flock_test.go`（5 项：`AcquireAndRelease`、`HeldReturnsNotOK`、`LazyMkdirParent`、`NilSafeClose`、`CloseIsIdempotent`） | T2，`crates/arbitrate-tools/tests/routines_flock.rs` 覆盖 `File::try_lock()` 获锁/释锁、**经 `std::env::current_exe()` 自派生子进程在三平台（Unix + Windows）实测跨进程持锁返回 `Ok(None)`**（区别于真实 I/O 错误）、拒绝符号链接/重解析点/目录、懒建 `0700` 父目录、幂等 `unlock`/Drop 释放与锁文件常驻 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_flock.rs`（4 passed, 0 failed；三平台实测待 CI） |
| `routines/run_test.go`（7 项：`NewRunID_FormatAndUniqueness`、`HeaderAndEvents`、`FailedAndKilledShapes`、`ConcurrentStdoutStderrSerialised`、`CloseIsIdempotent`、`ExclusiveOpen`；**`NilSafeMethods` 由 Rust 非空引用保障**） | T3，`crates/arbitrate-tools/tests/routines_run.rs` 覆盖 `YYYYMMDD-HHMMSS-<16 hex>` 唯一性（同秒 500 次零碰撞）、`schema_version = 1` 头与 `stdout`/`stderr`/`completed`/`failed`/`killed` 事件行、`0600` 权限、并发流写入单行无交错、`create_new` 独占创建与幂等关闭 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_run.rs`（3 passed, 0 failed） |
| `routines/env_test.go`（14 项：`LoadEnvFile_*` 7 项、`MergeEnv_*` 3 项、`DefaultSubprocess_EnvOverlay*` 4 项） | T3/T4，`crates/arbitrate-tools/tests/routines_env.rs` 覆盖缺文件 `Ok(None)`、注释/空行/空值/含 `=` 值/成对单双引号剥离/不成对保留/后者覆盖、缺 `=` 或空 key 或目录报错、`merge_env` 跨平台去重（Unix 精确键、Windows ASCII 大小写不敏感键，无重复键且字典序确定）、以及 `default_subprocess_spec` 应用覆盖与坏文件致命失败 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_env.rs`（3 passed, 0 failed） |
| `routines/gc_test.go`（11 项：`GCRuns_*` 10 项、`GCMalformedTriggers_OnlyJSONSuffix`） | T3，`crates/arbitrate-tools/tests/routines_gc.rs` 覆盖按数量/按时间/双轴合并裁剪、同秒 `mtime` 文件名降序破平局、**保护同目录 `<name>.lock` 不被删**、跳过子目录与符号链接、缺目录返 `Ok(0)`、默认常量、双轴禁用与 `.malformed/` 仅删 `.json` | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_gc.rs`（3 passed, 0 failed） |
| `routines/goal_job_test.go`（3 项）+ `routines/autopilot_job_test.go`（3 项） | T4，`crates/arbitrate-tools/tests/routines_subprocess.rs` 覆盖普通任务（`-p <prompt> --no-save --no-cron-tick [--yolo]`）、`goal`（`--no-cron-tick goal run <prompt>`）、`autopilot`（`--no-cron-tick autopilot run <prompt>`）、`autopilot` 优先于 `goal`、`project_root` 工作目录设置、`Job` JSON 往返与宿主环境+`cron/env` 不经 `childenv` 清洗透传 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_subprocess.rs`（2 passed, 0 failed） |
| `routines/tick_test.go`（10 项：`NoDueJobs`、`DueJobRuns`、`FailedSubprocess`、`TimeoutKills`、`LockHeldSkipsSilently`、`SubprocessBuildFailureRecorded`、`MultipleDueJobsRunInParallel`、`PerJobLockSerialisesRetries`、`GCSweepsOldRunsAndMalformed`、`ConcurrentMarkRunRaceFree`）+ `routines/speaker_test.go`（4 项） | T5，`crates/arbitrate-tools/tests/routines_tick.rs` 用进程/通知替身覆盖：无到期仍跑 trigger+GC、`next_run_at = None` 视为立即到期、到期并发执行、失败/超时/取消均走 `mark_run` 且消耗 `max_runs=1`、子进程构造/`RunRecorder`/`spawn` 失败（含 `uncleaned` 回滚清理）仍尝试 `mark_run`、单任务锁冲突跳过不消耗次数、全局 `tick.lock` 冲突静默跳过、`run_one` 绕过 `tick.lock` 仅占单任务锁、跨块 UTF-8 缓冲与 1024B 摘要、大输出并发排空不死锁、超长子进程超时杀死进程树且受 `POST_KILL_PIPE_DRAIN_GRACE` 有界排空不挂起、取消后跳过新触发派发并返回 `Err(RoutineError::Cancelled { partial })`、以及 `Notifier`（受 `Job.notify` 门控）与 `Webhook`/`Speaker`（独立于 `Job.notify`、panic 隔离、同步等待完成，覆盖 `cron.*` 与 `trigger.*` 成败四场景）分发序 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_tick.rs`（3 passed, 0 failed；三平台实测待 CI） |
| `routines/trigger_test.go`（8 项：`HappyPath`、`TTLExpired`、`MalformedQuarantined`、`MissingRequiredFields`、`FreshFileSkipped`、`MissingDirIsNotError`、`IgnoresNonJSON`、`Tick_TriggerDispatchedAlongsideJobs`） | T5，`crates/arbitrate-tools/tests/routines_trigger.rs` 覆盖 `trigger_id`/`prompt`/`created_at`/`project_root`/`ttl_minutes` 实际字段、纯 `std` RFC3339 解析（`Z`/`±HH:MM`/小数秒/闰年/非法时间隔离）、1 秒静置期及 `mtime > now` 未来时间戳静默跳过、按文件名确定性遍历、TTL 过期删除不运行、坏 JSON 与缺必填字段移入 `.malformed/`、跳过符号链接/子目录/非 `.json`、超时/取消杀进程树记 `Killed`、`subFn`/`RunRecorder`/`spawn` 失败仍删文件且不计入 `triggers_dispatched`、成功/失败均消费删除且不写 `jobs.jsonl`、单条失败不阻断其余触发及与 cron 任务同 tick 调度 | macOS arm64 本地通过：`crates/arbitrate-tools/tests/routines_trigger.rs`（3 passed, 0 failed） |
| `tools/wakeup/wakeup_test.go`（11 项：`Name`、`SchemaIdempotent`、`HappyPath`、`AutoNamePrefix`、`DelayBelowMinimum`、`DelayAboveMaximum`、`MissingFields`、`UnknownFieldRejected`、`PromptTooLong`、`StoreErrorReturnsWireFailure`；**`New_PanicsOnNilStore` 由 Rust 非空 `Arc<Store>` 类型系统在编译期保障**）+ `M4 §3.1/§3.4`（`PlanAnalyze` / 非只读 / `--no-save` / 端到端重启唤醒） | T6，`crates/arbitrate-tools/tests/wakeup_tool.rs` 覆盖工具名、静态冻结 schema 稳定、`60..=86400` 延迟（含负数 `-10` 与 `1/30/59` 走 `delay_too_short`、`86401` 走 `delay_too_long` 含 `24h`、`0`/缺失走 `InvalidArgs`）与 32 KiB 提示校验、未知字段拒收、`wakeup-<run_id>` 自动命名与 `[schedule: waking at <RFC3339>] (job ...)` 线格式、`@every <go_duration>` 往返、`store_error` 线格式失败、取消检查、**`is_read_only() == false` 与 `PlanAnalyze` 经 `Registry::dispatch` 及直调 `execute` 均返回 `PermissionDenied`**（已批准收紧偏差）、空目录与已有 `jobs.jsonl` 两基线在 `PlanAnalyze`/失败下零写盘、以及「`schedule_wakeup` 登记 → 重启新 `Store` → 固定时钟到期 `tick` → 执行一次并自动删除」完整闭环（完整 CLI `--no-save` 不注册 `schedule_wakeup` 归 Plan 6 验收） | macOS arm64 本地通过：`crates/arbitrate-tools/tests/wakeup_tool.rs`（3 passed, 0 failed；含已批准收紧偏差） |

## 4. T8 验证与交付

遵循 [AGENTS.md §验证](../../../AGENTS.md#验证) 与 [plan-review.md §4](../../workflows/plan-review.md#第一轮完整评审与集中修正)（M4 Plan 4+ 分层验证规范），避免逐任务重复跑全量工作区测试：

### 4.1 按任务定向测试（开发与修复循环使用）

- [x] **T1（`schedule` / `job`）**：`cargo test -p arbitrate-tools --locked --test routines_schedule -- -q`（macOS arm64：10 passed）
- [x] **T2（`flock` / `store`）**：`cargo test -p arbitrate-tools --locked --test routines_flock --test routines_store -- -q`（macOS arm64：4 + 6 passed）
- [x] **T3（`run` / `env` / `gc`）**：`cargo test -p arbitrate-tools --locked --test routines_run --test routines_env --test routines_gc -- -q`（macOS arm64：3 + 3 + 3 passed）
- [x] **T4（`subprocess` / `notify`）**：`cargo test -p arbitrate-tools --locked --test routines_subprocess -- -q`（macOS arm64：2 passed）
- [x] **T5（`trigger` / `tick` / `run_one`）**：`cargo test -p arbitrate-tools --locked --test routines_trigger --test routines_tick -- -q`（macOS arm64：3 + 3 passed）
- [x] **T6（`tools::wakeup`）**：`cargo test -p arbitrate-tools --locked --test wakeup_tool -- -q`（macOS arm64：3 passed）

### 4.2 跨模块回归与专项验收

- [x] **工具注册、权限与保留名回归**（验证 `D15` 27 工具白名单、`mcptool/bridge.rs` 保留名守卫及 `bgjob` 复用零回归；macOS arm64 全通过）：

```sh
cargo test -p arbitrate-tools --locked --test registry_tools --test plan_mode_tools --test contracts --test worktree_tools --test agent_tool --test bgjob -- -q
```

- [x] **依赖图与外部依赖黑名单专项**（默认与 `--all-features` 双验，macOS arm64 均 9/9 passed，证明 `arbitrate-tools` 未反向依赖 `agent`/`tui`/`surfaces` 且未引入 `chrono`/`time` 或 C-sys）：

```sh
cargo test --locked --test dependency_graph -- -q
cargo test --locked --all-features --test dependency_graph -- -q
```

- [ ] **平台与专项验收**：三平台原生 CI 覆盖 Unix（Linux/macOS）与 Windows 真实跨进程 `FileLock` 子进程互斥、`merge_env` Windows 大小写键去重、`ProcessTree` 超时进程树清理；Linux 原生 CI 覆盖 `cargo deny --workspace --locked check` 与 `x86_64-unknown-linux-musl` 纯静态 ELF 检查。

### 4.3 最终工作区门禁（集中执行一次，覆盖全部工作区编译、格式、静态检查及集成回归）

最终实现基线提交前集中运行以下三项（覆盖根 binary 与全部 8 library crate 的编译、lint 及既有 `cli_tools_whitelist` / `cli_scaffold` 等集成测试；若提交前无新代码输入变化，已通过且可复核的结果可复用）：

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

- [ ] 门禁通过后在功能分支提交并推送，等待 Linux / macOS / Windows 三平台原生 CI 全绿；随后更新 `docs/MIGRATION.md` §3.3 Plan 5 状态为「CI 已通过（待合并，实现 SHA ...）」并编写 `docs/archive/m4-plan5-routines-wakeup/README.md`，发起目标为 `main` 的 PR（merge commit 合入）。

## Review Status

- **状态**：已通过（已冻结）
- **计划基线**：正文第 1–229 行（含第 229 行末 LF，排除本节及前置空行），SHA-256 为 `98921c72868281d8b0056bbe74f2e8ae8f69af0e01f8dc06abf7f2620b0b55f3`
- **本次阶段**：完整评审（用户授权独立全量复评）
- **常规预算**：完整评审 2/3，首次增量评审 0/2
- **后续阶段及本次实际轮次**：独立全量评审 2 轮完成并满足开工门禁
- **评审基线**：[总纲](../../seek-rust-rewrite-plan.md)（Global Constraints 1–14）、[DECISIONS.md](../../DECISIONS.md)（`D01`–`D21`）、[m4-orchestration.md](../../plans/m4-orchestration.md)（§2–§4）、[CLI 审计](../../cli-source-audit.md)、[m2-state-schema.md](../../m2-state-schema.md)、[dependency_graph.rs](../../../tests/dependency_graph.rs)、[AGENTS.md](../../../AGENTS.md#验证)；Rust `main @ 2d6aa02`（`rust-toolchain.toml` `1.90.0`，含 `crates/arbitrate-tools/src/bgjob/{capture,proc_unix,proc_windows,proc_other}.rs`、`registry.rs`、`tools/agent.rs`）；本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（`internal/routines/{schedule,job,store,flock*,run,env,gc,notify,trigger,tick,webhook}.go`、`internal/tools/wakeup/wakeup.go` 及全部 12 份 `*_test.go`）
- **功能覆盖**：上游 Plan 5 全部 10 组 `routines` 模块与 `tools/wakeup`（12 份 `*_test.go` 实测共 **120** 项测试锚点：`routines` 109 项 + `wakeup` 11 项）均已映射至 T1–T6 与 §3 行为覆盖记录；已批准偏差（`jobs.jsonl` 损坏硬报错、`schedule_wakeup` 非只读与 `PlanAnalyze` 拒绝、`Arc<Store>` 编译期防 nil、子进程前置 `--no-cron-tick` 防递归）均有契约依据；Plan 6（`routinescli`/通知后端/启动 tick/`schedule_wakeup` 注册与 `D15` 第 28 工具开放/TUI/调度模板）与 M5（真实 TTS `Speaker`）延后归属均已明确划界。
- **完整评审覆盖及复核**：已完成（独立全量评审第一轮逐行核对剩余上游测试、`bgjob/capture.rs` 与 Windows 纯 `std` 接口并修正 6 项 P0/P1；第二轮通读全文核对 §2/§3 一致性与只读锁句柄防跟随边界后通过）
- **已解决 P0/P1**：
  - 首次完整评审已关闭（`M4P5-P0-01`–`03`、`M4P5-P1-01`–`05`、`M4P5-P1-R2-01`–`02`）：`@every` 纳秒精确解析与反序名称区间交换、`tick` `next_run_at.is_none_or` 到期与 `trigger` 超时/净化、`WakeupTool` `i64` 延迟与 `spawn_blocking`、M4 Plan 4+ 分层验证、公开 `atomic` 复用、`merge_env` 跨平台去重、通知 `catch_unwind`、`trigger` 完整 RFC3339 解析、`PipeReader::consume` `pub(crate)` 放宽及 120 项锚点计数校正。
  - `M4P5-IND-P0-01`（T5、§3）：对照 `bgjob/capture.rs:85-167` 补齐进程树执行器 4 项硬不变量——`\0` 参数预检、`SpawnError { uncleaned }` 有界回滚清理、`tokio::select! { biased; ... }` 并发驱动 `wait_leader_exit` 与管道消费防 64 KiB 写满死锁、退出/强杀后经 `tokio::join!` 施加 `CLEANUP_BUDGET` 与 `POST_KILL_PIPE_DRAIN_GRACE` 防止孙进程持管道挂死 `tick` 及流末非法 UTF-8 刷出。
  - `M4P5-IND-P1-01`（T2、§3）：对照 `tick_test.go:424-445` 补齐 `Store` 读路径进程内 `RwLock` 读锁与（仅在 `jobs.jsonl` 与 `.lock` 均已存在时）非跟随只读 `File::lock_shared()`，避免 Windows 并发读写共享冲突且严守无盘零建文件。
  - `M4P5-IND-P1-02`（T2、§3）：对照 `store.go:180-215` 明确 `Store::create(..., force=true)` 采用新周期的 `next_run_at`（不保留旧周期），仅保留 `created_at`/`run_count`/`last_run_*`/`last_status`/`last_error`。
  - `M4P5-IND-P1-03`（T5、§3）：明确 `tick` 取消后跳过派发新触发文件、阻塞 `RunRecorder`/`store.mark_run` 经 `spawn_blocking` 隔离、触发目录按文件名确定性遍历，且 `subFn`/`RunRecorder`/`spawn` 失败删触发文件但不计入 `triggers_dispatched`（对齐 `trigger.go:165-187`）。
  - `M4P5-IND-P1-04`（T1、T5、§3）：将 cron 5 字段识别固定为 `split_whitespace()`（兼容多空格/制表符且对 4/6 字段报明确错误、拒绝 `*/*`/`*/`/步长溢出），并明确 `trigger` `mtime > now`（未来时间戳/时钟回拨）静默跳过不 panic。
  - `M4P5-IND-P1-05`（T2、§3）：明确 Windows `FileLock` 使用纯 `std` `OpenOptionsExt::custom_flags(0x0020_0000)` + `MetadataExt::file_attributes() & 0x0400 == 0` 拒绝重解析点（零新增 `windows-sys`），并指定跨进程锁测试用 `std::env::current_exe()` 自派生子进程覆盖三平台。
- **未解决 P0/P1**：无
- **延后 P2**：无
- **最终开工结论**：**具备开工条件**（已冻结，待用户授权后可与 Plan 4 并行实施）
