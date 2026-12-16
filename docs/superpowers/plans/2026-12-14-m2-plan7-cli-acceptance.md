# M2 Plan 7（M2.4 + M2.5）：CLI 装配、7 子命令、产品二进制与 M2 阶段验收执行计划

> **状态**：r3，已按 [plan-review.md](../../workflows/plan-review.md) 完成完整评审与首次增量评审并冻结。实施时须先完成 D0 的表 3 回填。
> **实现分支**：`feat/m2-plan7-cli-acceptance`（开工前从已同步的 `main` 创建）
> **基线提交**：`main` @ `92c167e`（Plan 6 已由 PR #17 合并）
> **上游只读参考**：`/Users/finalSee/workspace/openC/seek` @ `cb27b90d2979f5f840526100b28ade586d034df9`（仅作静态源码核对，禁止运行或编译 Go）。此路径仅记录本次核对环境。各设备按总纲优先读取 `UPSTREAM-REFERENCE.local.txt`，再查 `UPSTREAM-REFERENCE.txt`。本地仓库或锁定对象缺失即停工，待开发者补齐路径与版本。
> **所属阶段**：[M2 阶段规划](../../plans/m2-headless-agent.md) §M2.4（Batch D：`D1`–`D3`）与 §M2.5（M2 阶段验收与 Linux musl 静态单二进制 CI 升级）
> **前置契约锚点**：[CLI 源码审计](../../cli-source-audit.md)、[M2 Schema 规范](../../m2-state-schema.md)、[M2 测试矩阵](../../m2-test-matrix.md)、[关键技术决策](../../DECISIONS.md)、[延后登记](../../deferred.md)

---

## 0. 目标与边界

本计划交付 `arbitrate` 真实产品二进制并完成 M2 无头 Agent 阶段收口：

1. **产品二进制入口与 CLI 骨架（D1）**：以手写解析器替换 M0 脚手架（`src/main.rs`），完整覆盖 32 个顶层 flag、12 个预分发动词（7 个 M2 实装 + 5 个 M4/M5 stub）、3 个位置车道 stub（`acp`/`goal`/`autopilot`）、严格帮助/互斥/短路顺序、`-list`、`-install`（接 `arbitrate_core::pathop`）与 Linux Landlock trampoline 首行入口。
2. **无头主循环与 7 车道装配（D2）**：接通 7 车道 `build_provider`、`opencatalog` 无头生命周期、`setup` 首次引导向导（TTY 门控）、`visioninput` 纯 Rust 头解析与 `fileroute`、双域 `hooks_trust`（`Scope::Hooks` + `Scope::Mcp`）、`-resume`/`-continue` 历史修复与续作继承、`-tools` 白名单（未知/M4 保留名返回 exit 2 且不带前缀）、`run_print`、`run_json`（定稿 10 类公开 NDJSON + 6 类隐藏事件）、SIGINT/SIGTERM 协作取消、`predict_next` 原子落盘、以及 `--no-save` 三目录无盘不变量。
3. **7 个预分发动词子命令与网络 Fetcher 注入（D3）**：实装 `session export`、`memory`、`checkpoint` + `undo` + `redo`、`skill`（含 `drafts`）、`hooks`，严格对齐 [CLI 源码审计](../../cli-source-audit.md) `J1`–`J17` 与 `tests/fixtures/cli-subcommands.json`；为 `skillmgr` 与 `skillinstall` 注入纯 Rust `HttpTarballFetcher` 与非交互 `GitSubprocessFetcher`。
4. **M2.5 阶段验收与 CI 升级（D4）**：将 `.github/workflows/ci.yml` 的 Linux musl 步骤升级为 `cargo build --bin arbitrate --locked --target x86_64-unknown-linux-musl` + ELF 静态校验（无 `PT_INTERP` / 无 `DT_NEEDED`）+ `-version` 冒烟；落盘端到端验收测试覆盖 [M2 测试矩阵](../../m2-test-matrix.md) 表 1 `#1`–`#12`、表 2 15 事件、表 3 10 类公开 NDJSON；完成 M2 里程碑文档收口。

### 明确不做（延后至 M3/M4/M5/M6）

| 入口 / 能力 | Plan 7 行为 | 归属阶段 |
| --- | --- | --- |
| 裸 `arbitrate`（无 `-p`/`-json`/管道） | 符合 D2.3 时先运行向导，成功或无需向导后输出 `"arbitrate: interactive TUI is not yet implemented"` 到 stderr，退出码 `1` | M3 |
| `-upgrade` / `-upgrade-force` / `-upgrade-dry-run` / `-upgrade-check` | 短路输出 `"not yet implemented"` 到 stderr，退出码 `1`（绝不请求 `whyiyhw/seek`） | M3 |
| Windows TUI 交互式 PATH 弹窗（`path_prompt_done` 交互提示） | M2 仅交付显式 `-install`；交互弹窗留待 TUI 接入 | M3 |
| `skill drafts show` 相似度检索（`skilldistill`） | `drafts show` 正常工作，跳过相似度段落（可选回调传 `None`） | M3 |
| 预分发动词 `worktree` / `cron` / `agents` | 输出 `"not yet implemented"` 到 stderr，退出码 `1` | M4 |
| 位置车道 `goal` / `autopilot` | 输出 `"not yet implemented"` 到 stderr，退出码 `1` | M4 |
| `-no-cron-tick` | 解析接受为 bool flag（M2 无 cron auto-tick，无副作用） | M4 |
| M4 4 个工具名（`agent`/`enter_worktree`/`exit_worktree`/`schedule_wakeup`） | 绝不注册、绝不出现在工具 schema；`-tools` 传入任一名称返回 exit `2` | M4 |
| 预分发动词 `keys` / `serve` | 输出 `"not yet implemented"` 到 stderr，退出码 `1` | M5 |
| 位置车道 `acp`、flag `-rpc` / `-benchmark` / `-dream` | 输出 `"not yet implemented"` 到 stderr，退出码 `1`（`-benchmark-out` 与 `-dream-write` 分别仅作 `-benchmark` / `-dream` 的附属修饰，单独传入时仅解析，继续正常调度） | M5 |
| `-theme` | 解析并校验值（`auto`/`dark`/`light`，不区分大小写；非法值 stderr 报错 exit `1`），M2 无头路径不渲染 TUI | M3 |

### 全局红线（对应 `DECISIONS.md` D01–D20）

- **零 Go 依赖与零 `.seek` 回退（D01）**：仅读写 `~/.arbitrate`（`$SEEK_HOME` 覆盖）与 `<canonical_project>/.arbitrate`；绝不回退 `~/.seek`/`.seek`；禁止旧 Go 配置、记录的发现、转换、导入与续写。构建、生成、测试、CI、发布及运行含间接依赖不得引入 Go 源码、产物或工具链。环境变量沿用 `SEEK_*`。
- **零新增外部 crate（D05）**：根 `Cargo.toml` 仅将已有 workspace crate 与已在 `[workspace.dependencies]` 中锁定的 crate（`tokio`/`reqwest`/`serde`/`serde_json`/`sha2`/`base64`）加入根 `[dependencies]`，不引入 `clap`/`is-terminal`/`image`/`chrono`/`time`/`openssl-sys`/`libz-sys`。TTY 检测使用 Rust 1.90 标准库 `std::io::IsTerminal`；图片尺寸解析使用纯 Rust PNG/JPEG/GIF 头解析器。
- **分层门禁不变（D02）**：`arbitrate-core` 与 `arbitrate-state` 保持零网络/零 UI/零 `tokio`/零 `landlock`；`tests/dependency_graph.rs` 在默认与 `--all-features` 下均通过。
- **冻结资产原样保留（D18）**：`assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`、`tests/fixtures/events/*` 字节不动。
- **前缀缓存与锁定成本（D03/D04）**：工具按名排序冻结；发送前仅处理副本；`-resume` 通过 `Tracker::set_base_locked` 恢复累计 token 与 `cumulative_cost_usd`。
- **三目录无盘不变量（D10）**：`--no-save` 必须通过「初始不存在三目录零创建」与「预置可信数据正例执行后三目录树与字节零改动」双基线验收。

---

## 1. 上游核定契约与跨层微调

### 1.1 `-json` 公开 NDJSON 线协议最终定稿（核定 `docs/m2-test-matrix.md` 表 3）

字段及省略条件、错误终止和事件顺序见唯一契约 [M2 测试矩阵表 3](../../m2-test-matrix.md#表-310-类-cli-公开-ndjson-投影映射表arbitrate--p--json)。D0 已完成回填。

### 1.2 `arbitrate-agent` 窄幅向后兼容补充（Task D0）

经核对 `crates/arbitrate-agent/src/session.rs` 现有实现，发现以下 CLI 装配必需的最小补充（全部向后兼容，不破坏既有调用方与测试）：

1. **类型化启动错误（`-tools` 精确返回 exit 2）**：
   - 现状：`SessionBuilder::start()` 将 `tools::assemble_session` 的 `SessionToolError` 通过 `.map_err(|e| e.to_string())?` 扁平化为 `String`。
   - 补充：在 `arbitrate_agent::session` 新增：
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq)]
     pub enum SessionStartError {
         UnknownTools(String),
         Cancelled,
         Other(String),
     }
     ```
     实现 `Display` / `std::error::Error`，新增 `SessionBuilder::start_detailed(self, storage: Storage, cancel: &CancelSignal) -> Result<SessionRuntime, SessionStartError>`；既有 `SessionBuilder::start(...) -> Result<SessionRuntime, String>` 委托 `start_detailed(...).map_err(|e| e.to_string())`。当 `assemble_session` 返回 `SessionToolError::UnknownTools { .. }` 时映射为 `SessionStartError::UnknownTools(err.to_string())`，CLI 据此无歧义输出裸错误（不加 `arbitrate:` 前缀）并退出码 `2`。
2. **恢复会话工具集变更警告**：
   - 在 `SessionBuilder::start_detailed()` 覆盖 `w.update_metadata(|m| *m.tools = ...)` 之前，若 `prior` 存在且 `prior.tools` 非空且与最终 `tools.registry().names()` 按集合比较不同，向 `diagnostics` 追加 `"tools: 工具集变了，缓存会失效一次"`（与上游 `applyToolsWhitelist` 一致；历史 `tools` 为空时不误报）。
3. **Checkpoint 生命周期**：沿用 `Agent` 的 `on_pre_turn` 和 `SessionBuilder` 传给 write/edit/bash 的同一管理器。快照由 `snapshotter` 在实际效果许可校验下触发，禁止再挂 `Policy::set_on_destructive` 重复创建。`SessionRuntime::shutdown` 在 `self.tools.shutdown().await` 之后、释放 `self.ledger` 写者锁之前，经 `tokio::task::spawn_blocking(move || cp.on_session_end()).await` 执行退出清理（按 `keep_on_exit` 清理或保留文件快照，保留 Git 快照）。`on_session_end()` 返回 `()` 且告警仅投递至 `CheckpointConfig.sink`，故不改动 `arbitrate-state`，由调用方（如 `headless.rs`）注入共享收集器 `CheckpointSink` 并在 `shutdown().await` 返回后统一输出至 stderr（维持 `-json` stderr 隔离）。无盘保持 `None`。
4. **延迟创建托管会话与取消守卫**：
   - `Storage` 新增向后兼容变体 `Storage::Create { store: Store, session: Session }`（保留既有 `Save`/`Memory`），使新会话先在内存中构造出稳定 `session.id`（供 `CheckpointConfig` 与 `skill_stats` 闭包绑定），`SessionBuilder::start_detailed` 仅在 `load_hooks`/`load_mcp`、`assemble_session`（含 `-tools` 白名单校验）及取消检查全部通过后才调用 `store.create(session)` 发布首行与写锁，杜绝 `-tools` exit 2 或启动取消在 `sessions/` 残留 0-turn 孤儿 `.jsonl`/`.lock`。
   - 区分显式 `-plan` 和继承值，给 builder 增加默认关闭的显式分析态选项，按 D2.6 在历史重放后、生成系统提示前应用。
   - `start_detailed` 在五处落实取消守卫：① `load_hooks` 前；② `load_hooks` 与 `load_mcp` 之间；③ 将 `SessionToolError::Discovery(DiscoveryError::Cancelled)` 显式映射为 `SessionStartError::Cancelled`；④ `assemble_session` 后先判取消（若取消立即 `tools.shutdown().await` 并返回 `Cancelled`，早于 `store.create` 与 `notify_session_start`）；⑤ 保留 `notify_session_start` 后的 `session.shutdown().await` 守卫。

---

## 2. 模块与目录布局

根包 `arbitrate` 同时暴露轻量库模块（`src/lib.rs`）与产品入口（`src/main.rs`），便于单元与集成测试直接注入 `stdin`/`stdout`/`stderr`/环境/时钟/fetcher 而不必全部起子进程，同时保留真子进程 E2E 测试验证二进制契约：

```text
Cargo.toml                          # 根 [dependencies] 引入已有 workspace crate + tokio/reqwest/serde/serde_json/sha2/base64
src/
  main.rs                           # 首行调用 arbitrate_tools::sandbox::run_trampoline_if_requested()，再进入 arbitrate::cli::run_process()
  lib.rs                            # pub mod cli;
  cli/
    mod.rs                          # run_process / run_with_env / 顶层调度（预分发动词、help、32 flag、互斥、短路、stub、无头入口）
    args.rs                         # 手写 Go 风格 FlagParser（单/双横线、=赋值、bool=true/false、--终止、flagsFirst 重排、子命令 FlagSet）
    help.rs                         # 顶层 usage 文本 + helpRequested 预扫描规则
    install.rs                      # -install 实现（Windows pathop + ProcessPathUpdate 部分成功语义；非 Windows 退出 1）
    provider.rs                     # 7 车道 build_provider（deepseek/anthropic/openai/gemini/glm/opencode/compatible）与优先级解析
    catalog.rs                      # opencatalog 无头生命周期（SEEK_OPENCODE_CATALOG、热缓存、后台刷新、--no-save cache_path=None、退出收敛）
    setup.rs                        # 首次引导向导（prompt_provider / prompt_api_key / run_setup_wizard；纯 I/O 可测 + TTY 门控）
    vision.rs                       # visioninput（imgrefs::detect_with + 纯 Rust PNG/JPEG/GIF 尺寸头解析 + [image: ...] 标记 + --no-save 零写盘）
    trust.rs                        # stdin_trust_prompt（支持 Scope::Hooks 与 Scope::Mcp 预览；非 TTY/管道/-json/--no-save 恒 fail-closed）
    headless.rs                     # 会话加载/创建/repair/sticky 继承/SessionBuilder 装配/run_print/SIGINT/predict_next/shutdown
    json_out.rs                     # run_json 与 10 类 JsonLine 序列化（精确 omitempty + 6 隐藏事件过滤）
    fetchers.rs                     # HttpTarballFetcher（reqwest HTTPS + 32 MiB 流式上限）与 GitSubprocessFetcher（非交互 git clone）
    subcommands/
      mod.rs                        # 7 实装动词 + 5 M4/M5 stub 动词分发
      session.rs                    # session export [id] [-o <file>]
      memory.rs                     # memory list|show|search|archive|add|help
      checkpoint.rs                 # checkpoint list|restore|prune|help + 顶层 undo / redo
      skill.rs                      # skill install|uninstall|update|list|status|stats|create|drafts|help
      hooks.rs                      # hooks list|check|trust|audit|help
tests/
  cli_scaffold.rs                   # 更新为验证真实 arbitrate CLI 基础入口与 stub 行为（替代 M0 脚手架断言）
  cli_contract.rs                   # 扩展为对真实 arbitrate 二进制驱动 tests/fixtures/cli-contract.json 全量契约测试
  cli_subcommands.rs                # 新增：对照 tests/fixtures/cli-subcommands.json 验证 M2 7 组子命令行为、退出码与 J1-J17 特例
  sandbox_trampoline.rs             # 新增：Linux 产品二进制 arbitrate Landlock trampoline 端到端测试（闭合 Plan 4 M2.4 交接）
  m2_acceptance.rs                  # 新增：M2.5 表 1 #1–#12、表 2/表 3、--no-save 三目录双基线、7 车道本地回环验收
```

---

## 3. 分批实施任务（TDD 顺序：D0 → D1 → D3.1 → D2 → D3.2 → D4）

### Task D0：前置契约回填、依赖接线、Trampoline 首行入口与 `arbitrate-agent` 微调

**文件范围**：
- `docs/m2-test-matrix.md`（仅回填表 3 `-json` 最终核定字段与规则）
- `docs/MIGRATION.md`（仅将 Plan 6 行状态补记为「已签收（PR #17，合并 SHA `92c167e`）」）
- `Cargo.toml`、`Cargo.lock`（仅根包新增 workspace 已有依赖并移除根 `[dev-dependencies]` 重复项，零新增第三方 crate；单次刷新 `Cargo.lock` 后须核对 diff 仅更新根包 `arbitrate` 依赖边，再全程使用 `--locked`）
- `crates/arbitrate-core/src/imgrefs.rs`（新增 `pub fn detect_with(text: &str, is_file: impl FnMut(&str) -> bool) -> Vec<String>` 镜像 `filerefs::detect_refs_with`，原 `detect` 保留为薄包装）
- `crates/arbitrate-agent/src/session.rs`（§1.2 的类型化错误、`Storage::Create`、工具集诊断、显式分析态、五处取消守卫和 `spawn_blocking` 退出清理）
- `src/main.rs`、`src/lib.rs`、`src/cli/mod.rs`、`tests/sandbox_trampoline.rs`。D0 先导出可编译的空 `cli` 模块并保留普通启动脚手架。D1 接管入口，先接短路链，D2/D3 分别替换无头和子命令占位。沿用 Tokio `rt` 的 current-thread runtime，依赖仅按允许表加入，锁文件仅更新根包依赖边。

**接口与行为要求**：
1. `src/main.rs` 进程第一条可执行语句必须为 `arbitrate_tools::sandbox::run_trampoline_if_requested();`（在创建 Tokio runtime、解析任何 flag、打开任何文件之前）。
2. `tests/sandbox_trampoline.rs`（`#[cfg(target_os = "linux")]`）：
   - 调用真实产品二进制 `env!("CARGO_BIN_EXE_arbitrate")` 验证：
     - 传入 `TRAMPOLINE_ARG` + 合法 base64 选项（`allow_network: true`，`writable_dirs: [allowed_dir]`）时，在允许目录写入成功、在允许目录外写入被 Landlock 拒绝（若宿主内核不支持 Landlock，按 `sandbox::capabilities().fs_write` 诚实分支校验 fail-closed 行为）；允许和拒绝目标须置于不同目录。按既有 trampoline 测试隔离子进程临时目录，确保拒绝目标不落在隐式可写的 `temp_dir()` 等路径内。
     - 传入 `TRAMPOLINE_ARG` + `allow_network: false` 时 fail-closed 返回退出码 `127` 且不执行目标命令；
     - 传入 `TRAMPOLINE_ARG` + 损坏 base64 时 fail-closed 返回退出码 `127`。
3. `arbitrate-agent` 单元测试覆盖：
   - `SessionBuilder::start_detailed` 传入未知工具名或 M4 保留名（`agent`/`enter_worktree`/`exit_worktree`/`schedule_wakeup`）返回 `Err(SessionStartError::UnknownTools(_))`；
   - 恢复历史带非空 `tools` 且本次白名单变化时，`diagnostics` 包含 `"tools: 工具集变了，缓存会失效一次"`；同集合不同顺序或历史 `tools` 为空时不报；
   - 用真实工具验证允许写入按轮门控，拒绝或效果前取消无快照，退出经 `spawn_blocking` 调用 `on_session_end()` 并按 `keep_on_exit` 两态处理（通过测试 `CheckpointSink` 断言清理告警），禁写模式无副作用。补测 `Storage::Create` 在 `UnknownTools` 或 `Cancelled` 返回时 `sessions/` 零 `.jsonl`/`.lock` 残留、五处启动取消释放锁与子进程、以及显式分析态覆盖恢复执行态。

**验收命令**：
```sh
cargo test -p arbitrate-core -p arbitrate-tools -p arbitrate-agent --locked -- -q
cargo test --test dependency_graph --locked -- -q
cargo test --test dependency_graph --all-features --locked -- -q
cargo test --test sandbox_trampoline --locked -- -q
```

---

### Task D1：手写 CLI 解析器、32 Flag、预分发动词、短路链、`-list`、`-install` 与 Stub

**文件范围**：
- `src/main.rs`（接入 `run_process()`）、`src/cli/{mod.rs, args.rs, help.rs, install.rs}`
- `src/cli/subcommands/mod.rs`（5 个 M4/M5 stub 动词 + 7 个 M2 动词路由骨架）
- `tests/cli_scaffold.rs`、`tests/cli_contract.rs`。先移除 M0 对 `-install` 的无条件子进程调用，Windows 仅走替身。

**核心契约与边界（严格对齐 [cli-source-audit.md](../../cli-source-audit.md) 与 `tests/fixtures/cli-contract.json`）**：

1. **手写 Go 风格 `FlagParser`（`src/cli/args.rs`）**：
   - 支持 `-name val`、`--name val`、`-name=val`、`--name=val`；单横线与双横线等价；重复标量 flag 后者覆盖前者。
   - Bool flag 语义镜像 Go `flag` 包：裸 `-flag` / `--flag` 置 `true`（**不吞下一个位置参数**）；仅 `-flag=true|false|1|0|t|f|T|F|TRUE|FALSE|True|False` 形式接受显式布尔值。
   - Int flag 采用有符号 64 位、基数 0 解析，覆盖十进制、前导零八进制、`0o`、`0x`、`0b`、合法下划线、非法值及溢出。顶层解析失败向 stderr 输出错误与 usage 并退出 `2`，叶命令按 D3 处理。
   - 遇到第一个非 `-` 参数或裸 `-` 停止 flag 扫描（保留剩余位置参数）；遇到 `--` 停止扫描并消费 `--`。
   - 提供 `flags_first(args: &[String], value_flags: &[&str]) -> Vec<String>` 供 `session export` 使用（仅支持值 flag 与 bool flag 重排到位置参数之前，镜像 `internal/sessioncli/sessioncli.go`）。
2. **顶层精确调度顺序（`src/cli/mod.rs`）**：
   1. **空参 / 预分发动词**：检查 `argv[0]`（不含程序名）是否命中 12 个预分发动词之一：
      - M2 实装 7 个：`skill`、`memory`、`session`、`checkpoint`、`undo`、`redo`、`hooks`（完整逻辑在 Task D3 接入）。
      - M4/M5 stub 5 个：`worktree`、`cron`、`agents`、`keys`、`serve` → stderr 输出 `"arbitrate: <verb>: not yet implemented\n"`，退出码 `1`。
   2. **Help 预扫描（`help_requested`）**：
      - 仅 `argv[0] == "help"` 视为动词 help；
      - `-h` 或 `--help` 在 `--` 之前的任意位置均命中（`["-p", "-h"]` 命中，`["--", "-h"]`、`["-p", "help"]` 不命中）；
      - 命中后向 **stdout** 打印完整 usage（含版本、32 flags、子命令摘要、品牌为 `arbitrate`），退出码 `0`。
   3. **解析 32 个顶层 flags**：
      - 完整支持 `cli-contract.json` 中全部 32 个 flag 名与默认值：
        `p`, `model`, `max-turns` (`200`), `max-tokens` (`0`), `auto-continue`, `yolo`, `plan`, `json`, `resume`, `continue`, `no-save`, `no-suggest`, `no-cron-tick`, `list`, `no-project-md`, `provider`, `base-url`, `provider-name` (`"Compatible"`), `theme` (`"auto"`), `rpc`, `benchmark`, `benchmark-out`, `version`, `upgrade`, `upgrade-force`, `upgrade-dry-run`, `upgrade-check`, `install`, `dream`, `dream-write`, `keep-checkpoints`, `tools`。
      - **特例 J9**：`-help` 与 `--h` 不在预扫描集合内，由 `FlagParser` 识别为 help 请求：向 **stderr** 打印 usage，退出码 **`0`**（不打印 `arbitrate:` 错误行）。
      - 未知 flag 或非法值：向 **stderr** 打印错误与 usage，退出码 **`2`**。
   4. **互斥检查（早于所有短路）**：
      - `-yolo` 与 `-plan` 同时为 `true` → 返回错误 `"--yolo and --plan are mutually exclusive"`（stderr `arbitrate: ...`，退出码 `1`）。
   5. **严格短路顺序（均无需 API key）**：
      1. `-version` → stdout 输出 `arbitrate <CARGO_PKG_VERSION>`，退出码 `0`。
      2. `-upgrade` / `-upgrade-dry-run` / `-upgrade-force` → stderr 输出 `"arbitrate: -upgrade: not yet implemented\n"`，退出码 `1`。
      3. `-upgrade-check` → stderr 输出 `"arbitrate: -upgrade-check: not yet implemented\n"`，退出码 `1`。
      4. `-install` → 调用 `install::run_install()`：
         - 非 Windows 返回 `arbitrate: install: adding arbitrate to PATH is only supported on Windows`，stderr，exit 1。
         - Windows 取 exe 父目录，复用 `pathop::is_in_user_path` 和 `is_in_path`，按 `pathprompt.go:72–109` 分别提示用户 PATH 已有、仅进程 PATH 已有、缺失后添加成功。缺失时用 `ensure_in_path_with_broadcast`。后端错误 exit 1，`ProcessPathUpdate` 明示持久化结果，保留成功写入与广播，pathop 层验证重试可补齐进程 PATH。CLI 再次运行若用户 PATH 已存在，仅按上游提示重开终端。
         - 三平台以 `WindowsBackend` 替身和 `ensure_in_path_windows(dir, true, backend)` 验证两种已有状态、缺失、幂等、部分成功与重试、后端失败、广播次数（`run_install_with` 检查替身 `process_path()` 时按 `;` 分隔 + `pathop::clean_windows` + `eq_ignore_ascii_case` 匹配，不误用非 Windows 版的 `is_in_path_with`）。禁止在测试中写真实 PATH 或注册表。
   6. **`-theme` 校验**：仅接受 `auto` / `dark` / `light`（忽略大小写）；否则 stderr 报错退出码 `1`。
   7. **`-list` 短路（无需 API key，纯只读）**：
      - 通过 `arbitrate_state::session::Store::resolve()` 定位会话目录并调用 `store.list()`（不创建目录；若目录不存在返回空列表；不可读损坏会话向 stderr 输出 `"warning: skipped unreadable session: ..."`）。
      - 空列表打印 `"no saved sessions in <dir>"` 到 stdout；非空按更新时间倒序格式化表格（列：`ID`, `UPDATED (UTC)`, `MODEL`, `TURNS`, `TOOLS`, `PARENT`），退出码 `0`。 按 `printSessionList` 断言 UTC 秒、10 字节模型截断的 UTF-8 安全处理、工具调用数和缺省父 ID `-`。
   8. **阶段 stub**：仅原始 `argv[0]` 可命中 `acp` / `goal` / `autopilot`。另按已解析值拦截 `-rpc`、非空 `-benchmark`、`-dream`（`-dream-write` 与 `-benchmark-out` 单独传入时仅解析，不触发 stub）。按 §0 退出，早于凭据校验。覆盖 `-list -rpc`、`-list acp`、`-version goal`、`acp -h` 及单独 `-dream-write -p ...`。
   9. **入口选择**：`-json`、非空 `-p` 或管道输入进入 D2 无头路径。普通交互入口先按 D2.3 判断向导，之后 stderr 输出 `arbitrate: interactive TUI is not yet implemented` 并退出 `1`。用 Rust 注入终端状态覆盖，不用空管道模拟 TTY。D1 先验收分发结果，D2/D3 再跑对应真实处理器。

**验收命令**：
```sh
cargo test --test cli_scaffold --test cli_contract --locked -- -q
cargo test --lib --locked cli:: -- -q
```

---

### Task D2：7 车道 Provider、OpenCatalog、Setup 向导、Vision/File 路由、信任提示与无头运行循环

**文件范围**：
- `src/cli/{provider.rs, catalog.rs, setup.rs, vision.rs, trust.rs, headless.rs, json_out.rs}`
- `src/cli/mod.rs`（接入无头执行主路径）
- `crates/arbitrate-state/src/session/store.rs`（持锁修复提交），`crates/arbitrate-tools/src/tools/plan/{mod,reconstruct}.rs`（复用原重放配对规则构造修复候选），`crates/arbitrate-llm/src/opencatalog/catalogue.rs`（可取消刷新），保留原公开入口。不得令 state 依赖 tools 或 agent。
- 模块单测与 `tests/m2_headless.rs`、`tests/cli_json_ndjson.rs`、`tests/cli_plan_resume.rs`，补齐对应 crate 的单测。D3.1 的两个实现先于 D2 按独立批次交付。

**分模块规格**：

#### D2.1 `provider.rs` — 7 车道路由与优先级

按上游 `cmd/seek/main.go:3770-3960` 实现 `build_provider(opts: &ProviderBuildOptions, cfg: &Config, env: EnvLookup) -> Result<BuiltProvider, String>`：

| `--provider` | 环境变量 Key | Endpoint 覆盖优先级 | 默认模型 | `Lane` 类型 | `prov_label` |
| --- | --- | --- | --- | --- | --- |
| `deepseek` | `DEEPSEEK_API_KEY` | `https://api.deepseek.com` 前缀 | `deepseek-flash` | `Lane::DeepSeek(Arc<Client>)` | 上游空标签，展示用 DeepSeek |
| `anthropic` | `ANTHROPIC_API_KEY` | `https://api.anthropic.com` 前缀 | `claude-sonnet-4-20250514` | `Lane::Provider(AnthropicProvider)` | `"Anthropic"` |
| `openai` | `OPENAI_API_KEY` | `https://api.openai.com/v1/chat/completions` | `gpt-4o` | `Lane::Provider(OpenAiProvider)` | `"OpenAI"` |
| `gemini` | `GEMINI_API_KEY` | `https://generativelanguage.googleapis.com` 前缀 | `gemini-2.0-flash` | `Lane::Provider(GeminiProvider)` | `"Gemini"` |
| `"glm"` | `GLM_API_KEY` | `GLM_BASE_URL` > `config.providers["glm"].base_url` > `--base-url` > `https://open.bigmodel.cn/api/paas/v4/chat/completions` | `glm-5.3` | `Lane::Provider(CompatibleProvider("GLM", OpenAiProvider))` | `"GLM"` |
| `"opencode"` | `OPENCODE_API_KEY` | `OPENCODE_BASE_URL` > `config.providers["opencode"].base_url` > `--base-url` > `https://opencode.ai/inference/go/openai/v1/chat/completions` | `deepseek-v4.1-flash` | `Lane::Provider(CompatibleProvider("OpenCode", OpenAiProvider))` | `"OpenCode"` |
| `compatible` | `OPENAI_API_KEY` > `DEEPSEEK_API_KEY` > `config::key_for_with(cfg, provider_name, env)`（含同名配置） > 空 | 显式 `--base-url` 必填 | 空字符串 | `Lane::Provider(CompatibleProvider)` | `provider_name`（默认 `"Compatible"`） |

**关键细节**：
- 用 `config::load_from` 读 Rust 配置，解析失败按 `main.go:3783–3812` 仅用环境。前六行 key 均为非空环境值优先于对应配置，缺失报错。显式 provider 优先，按上游精确匹配名称。未指定时先按 DeepSeek → Anthropic → OpenAI → Gemini → GLM 的首个有 key 车道选择，再取非空 `cfg.default_provider`，最后 DeepSeek。OpenCode 不凭 key 自动选中，`--base-url` 不隐式选择 compatible。
- 按 `main.go:3814–3904`，前四个车道不消费 `--base-url` 或配置中的端点。不要把选出的密钥发给未授权端点。GLM/OpenCode 用 `base_url_for_with` 取非空覆盖，优先于 flag。所有 `Lane::Provider` 内部用 `Arc<dyn Provider>`，适配器用现有构造器。
- `compatible` 车道当解析到的 `api_key` 为空时，允许正常构造 `OpenAiProvider`，且底层 `OpenAiProvider` 已满足 **D06**（完全不发送 `Authorization` 头）。
- GLM / OpenCode / OpenAI / compatible 使用完整 POST 地址。传入构造器前拒绝非 HTTP(S)、缺少 host 或含凭据的端点，错误脱敏。生产沿用各客户端默认代理策略。
- 离线测试先断言所选生产端点、key 与模型，再通过注入构造器替换为回环 URL，禁用代理。DeepSeek 可用 `Client::with_options`，生产用 `Client::new`。测试接缝不得增加产品 flag 或环境后门。
- 返回 `BuiltProvider { lane, prov_label, model_default, opencode_key: Option<String> }`。 名称相同的自定义 compatible 不能触发订阅目录刷新，须保留实际车道标识。

#### D2.2 `catalog.rs` — `opencatalog` 无头生命周期

仅实际 OpenCode 车道且 `enabled_from(env("SEEK_OPENCODE_CATALOG").as_deref())` 时启动。`0|false|off|no` 禁用时零请求并保留内置基线。测试注入 `CatalogClient::with_options`，隔离进程级 Catalogue、pricing 和 budget 覆盖。
1. 用 `opencatalog::cache_path(&paths)` 得到 `$SEEK_HOME/opencode-catalog.json`，无盘也可读。仅保存模式提供刷新写路径，无盘传 `None`。
2. 同步 `load_cached(&path)`，缺失、无效或过期均不阻塞推理。
   - 若 `snapshot.usable(now)` → 立即调用 `catalogue.install(snapshot)`（注入 `pricing` 与 `budget` 运行时覆盖表）；
   - 若 `snapshot.fresh(now)` → 跳过网络刷新。
3. 非 fresh 时后台刷新。在 `crates/arbitrate-llm/src/opencatalog/catalogue.rs` 为 `Catalogue::refresh` 抽取共享实现并新增：
   ```rust
   pub async fn refresh_until<F>(
       &self,
       client: &CatalogClient,
       api_key: &str,
       cache_path: Option<&Path>,
       cancelled: F,
   ) -> Result<Option<usize>, CatalogError>
   where
       F: std::future::Future<Output = ()>,
   ```
   仅在 `client.fetch` 等待期间响应 `cancelled` 并返回 `Ok(None)`（不改动公开 `CatalogError` 枚举与 `opencatalog.rs`，避免 llm 反向依赖 tools）；获取快照后沿用原有串行发布逻辑，持有并等待 `spawn_blocking` 句柄后返回 `Ok(Some(count))`；既有 `Catalogue::refresh` 保留为薄包装。失败保留可用基线，不令推理失败。
4. 所有退出路径取消未完成 fetch 并等待外层任务，已开始发布的工作必须收尾。分别用阻塞 fetch 和受控发布验证取消与等待，禁止对整个刷新丢弃 future 或超时遗弃发布。

#### D2.3 `setup.rs` — 首次引导向导

- 仅普通入口、stdin 为 TTY、未指定 provider、`config::load_from` 成功、无任何环境或配置密钥且允许写入时触发（`config::load_from` 失败时 `should_trigger_wizard` 立即返回 `false`，对齐 `setup.go:241–244`）。无头 `-p` / `-json` / 管道、非 TTY、无盘和 D1 短路均零向导读取。无头按 D2.1 正常选路与校验，允许匿名 compatible。
- 以 stdin 读取、stderr 提示。`setup.go` 的 1–6 依次为 DeepSeek、Anthropic、OpenAI、Gemini、OpenCode、GLM，也接受忽略大小写的名称。选择非法或 key 去空白后为空则重试。DeepSeek 单独执行 10 秒、1 token 的验证，失败后等用户继续，EOF 中止且不保存。注入 I/O、TTY 和探测替身，覆盖成功、失败继续、中止及写入失败。
- 保存前严格重读现有配置，加载失败不得覆盖。`config::set_key` 更新对应项，只有默认车道为空才写 `default_provider`，保留其他字段，经 `save_to` 持久化并给出品牌适配后的路径、环境变量及 GLM 提示。成功后回到 D1 的 M3 入口。

#### D2.4 `vision.rs` — `visioninput` 路由与纯 Rust 图片尺寸解析

- 复用 `arbitrate_core::imgrefs::detect_with(text, |literal| std::fs::metadata(canonical_cwd.join(literal)).is_ok_and(|m| m.is_file()))`（自带 stat 门与 `@` 前缀剥离，且相对路径相对 `canonical_cwd` 解析，与 `fileroute.rs` 一致，不耦合进程 CWD）发现图片引用。
- 复用 `arbitrate_deepseek::is_vision_model(model)` 判定模型是否支持原生图片输入（与上游 `deepseek.IsVisionModel` 同源单一事实源）。
- 纯 Rust 图片尺寸解析器（~80 行，零外部依赖）：
  - **PNG**：校验 8 字节签名 + `IHDR` chunk，读取大端 `u32` width/height；
  - **JPEG**：扫描 `0xFF` 标记至 `SOF0`–`SOF3`/`SOF5`–`SOF7`/`SOF9`–`SOF11`/`SOF13`–`SOF15`，读取大端 `u16` height/width；
  - **GIF**：校验 `GIF87a`/`GIF89a`，读取小端 `u16` width/height；
  - **其他（WebP/BMP 等）**：优雅降级为仅显示字节大小（如 `2 KiB`），永不报错。
- 标记族不变量（对齐 `TestVisionMarker_Family`）：所有标记均以 `"[image: "` 开头：
  - 不支持视觉模型：`[image: <name> — 当前模型不支持图片输入，/model deepseek-flash 切换]`
  - 正常附加：`[image: <name> — attached natively · <W>x<H> · <human_bytes>]`（无尺寸时省略 `<W>x<H> · `）
  - 读取或入库失败沿用 `visioninput.go` 对应带内注记。保留原文，有标记时追加 `\n\n` 与按检测顺序用 `\n` 连接的各块。大小用 B、整 KiB 或一位小数 MiB。支持的格式缺尺寸仍可附加。
- **`--no-save` 零写盘保证（D10）**：
  - 两种模式先按原文件名与资产层 MIME 规则校验常规文件，最多读取 32 MiB + 1 字节判超限。保存时用 `assets::store_image(&assets_dir, orig_name, &bytes)`，将返回的资产名填入 `ImagePart.asset`，URL 留空。
  - `save == false`：严禁调用 `store_image` 或创建 `projects/<pid>/assets/`；在校验大小与 MIME 后于内存中直接 base64 编码为 `ImagePart { asset: String::new(), url: format!("data:{mime};base64,{b64}") }`（不写任何磁盘文件），若非支持格式或超限则走带内降级提示。`vision::route` 收集附件时按 `!part.asset.is_empty() || !part.url.is_empty()` 判定（确保无盘内联图片确实进入返回列表）。

#### D2.5 `trust.rs` — 双域项目信任提示（Hooks + MCP）

- 实现适配器函数匹配 `arbitrate_agent::hooksconfig::ApproveProject`（`FnMut(TrustPreview<'_>) -> bool`）：
  - 根据 `preview.scope`（`Scope::Hooks` vs `Scope::Mcp`）向 stderr 渲染清晰的安全审查预览（项目物理路径、配置文件路径、SHA-256 摘要前 16 位；`Scope::Hooks` 时额外列出将要执行的 hook 名称与命令）。
  - 同步 `ApproveProject` 入口先判 `cancel.is_cancelled()` 立即返回 `false`；等待输入时须能响应取消。可由独立输入线程与独立信号监听驱动取消，避免占用唯一的运行时线程等待本线程处理信号。仅 `stdin_tty && !json_mode && !no_save` 的文本启动可交互，按域分别读取 `y` / `yes`，其余输入或 EOF 拒绝。非 TTY、管道、`-json`、无盘时不提供交互回调。`ProjectGate` 同一份字节作哈希和解析，未匹配时把 gate 诊断写 stderr，无盘不依赖回调发警告，未授权项目零子进程，用户配置独立生效。
  - **注意 `--no-save` 已授权正例（D10）**：若项目在 `trusted-projects.json` 中已有匹配 SHA-256 的授权记录，`ProjectGate` 会在调用 `approve` 回调之前直接放行，因此预置授权后 `--no-save` 下项目 hooks 与 MCP 均可正常执行且不写入 `trusted-projects.json`。

#### D2.6 `headless.rs` & `json_out.rs` — 会话生命周期、运行、取消与输出

1. **无头启动和输入**：按 D1 完成短路，D2.1 构造 provider 并管理 D2.2 的刷新句柄。为会话启动、附件上传、推理和预测共享取消源。在首次异步操作前注册信号，所有提前返回走统一收尾。按 `main.go:2307–2328,3654–3670` 在路由附件前解析提示。
   - 若 `-p` 非空，直接返回 `-p` 文本（**不从 stdin 读取提示词，信任审批见 D2.5**）；
   - 仅当 `-p` 为空且 stdin 非终端（管道/重定向）时读取全部 stdin；
   - 不 trim，保留换行和纯空白，只有空串时报错 `"empty prompt (pass -p or pipe text on stdin)"`。
2. **会话加载 / 创建 / 修复**：
   - 解析规范物理工作目录：`canonical_cwd = canonical_project_root(&std::env::current_dir()?)?`。
   - 通过 `arbitrate_state::session::Store::resolve()` 定位托管会话目录（遵守 `$SEEK_SESSIONS_DIR` > `$SEEK_HOME/sessions`）。
   - 非空 `-resume` 优先于 `-continue`。后者用 `latest_id()` 选最近会话，禁止用严格 `latest()` 预读残尾。目标不存在、损坏或锁冲突均明确报错，不创建替代会话。无目标时分别使用 `Storage::Create { store, session: new_session }`（先在内存生成稳定 ID，延迟至 `start_detailed` 校验与取消守卫通过后落盘发布）或 `Storage::Memory(None)`。
   - 持久恢复取 `open_for_resume` 返回的 `ResumeOutcome { writer, warnings }`，在同一写者锁内清除未提交尾段。无盘用 `load_committed_prefix_readonly` 取 `LoadOutcome { session, warnings }`，不建锁、不改原文件。两者告警均入 stderr。仅已提交前缀可参与下列处理。
   - 按 [Plan 5 B2-S1](2026-12-10-m2-plan5-tools-mcp.md) 先 `plan::reconstruct_workflow` 重放原文。末批配对复用 tools 的原规则，按同批唯一非空 ID、同名、一次消费判定。保留有效配对的计划调用、结果原文及相对顺序，含损坏批准。清除未完成调用和未消费的孤儿、重复结果，不能因删除而消解原 ID 歧义。普通无计划结果历史沿用 `Session::repair`。
   - 在副本上构造候选并再次重放，对比决定（含显式退出）、步骤、活动游标。不一致或无法保留决定就终止，不保存修复。按消息内容判断变更，覆盖仅改 `tool_calls`、仅补空工具内容、删除尾消息，不能只看删减计数。
   - state 新增受限的 `SessionWriter` 修复入口，仅对已提交且无待追加内容的当前会话替换修复消息，维护 `needs_rewrite`，沿用绑定 ID 和旧提交边界，在原锁内 `save_atomic` 成功后才交给 `Storage::Save`。失败停止，禁止追加或调用模型。无盘只更新副本及 `committed_message_count = messages.len()`，交给 `Storage::Memory(Some(sess))`。无改动不重写，实际修复打印提示。
3. **Sticky 继承（仅在存在已加载会话时）**：
   - 若 `--model` 标志为 `""`（注意与 `""` 比较，非 `model_default`）→ 继承 `loaded.model`；
   - 若 `!flags.yolo` → 继承 `loaded.yolo`；
   - 若 `!flags.plan` → 继承 `loaded.plan`；
   - `effort`：新会话默认 `"max"`；恢复会话继承 `loaded.effort`。
   - 非空显式模型 > 非空保存模型 > D2.1 默认值。compatible 没有默认模型时保留空值，按上游交给端点处理。保留原始 `flags.plan` 与继承后的值以区分启动意图。
4. **权限与工作流初始化**：
   - 无头模式基础偏好：`if yolo { Preference::Yolo } else { Preference::Deny }`（绝不用 `Ask` 阻塞无头流程）。
   - 继承计划标志仅作为 `Unrecorded` 的默认工作流。builder 先 `bridge.restore`，按 transcript 恢复批准执行、调整分析、取消退出或损坏批准清空步骤并转分析。显式 `-plan` 最后强制 `PlanAnalyze`，在组装工具和系统提示前生效。不得恢复 `pre_approved` 或绕过本次偏好。保持 `ask_user` 禁用，headless `propose` 无现场审批，分析态拒写。
5. **上下文与依赖装配（`SessionBuilder`）**：
   - `projectmd`：若 `!flags.no_project_md`，调用 `arbitrate_core::projectmd::load(&canonical_cwd.to_string_lossy())`，用返回值的 `section()` 填充 `project_section`，非普通文件、64 KiB 截断和原始字节计数复用 M0 契约，读取错误写 stderr。
   - `skills` 用 `skill::load(&LoadOptions { project_dir: Some(canonical_cwd.clone()), user_skills_dir: Some(paths.user_skills()) })`，将 `SkillSet` 以 Arc 注入并报告 `LoadStats.errors`。
   - 将 `ProjectMemory::load_or_create(&paths, &canonical_cwd, now)` 和 `Soul::load_from_paths(&paths)` 结果接入 `builder.memory`，失败诊断后降级。无盘改用 `ProjectMemory::load_read_only` 并只读已有 Soul，缺失不创建。禁用自动写入、记忆工具、观察提炼、审计、统计、快照和新授权。
   - `checkpoint` 仅保存模式构建。`CheckpointConfig` 使用 `paths.root()`、会话 ID（新建取内存中 `new_session.id`，恢复取 `writer.id()`）、规范项目和 cwd、`keep_checkpoints` 及共享 `Mutex<Vec<String>>` 告警收集 `CheckpointSink`，包装为 Arc 进入 `builder.config.checkpoint`，见 §1.2.3。
   - `skill_install`：注入 `HttpTarballFetcher` 与 `GitSubprocessFetcher`（见前置 D3.1）。
   - `skill_stats`：若 `!no_save`，绑定 `StatsWriter::new(paths.user_skill_stats())` 与动态 `EnvFn`（含调用时 `ts`、`model`/`provider`/`session_id`/`project_id` 取 `ProjectMemory::id()`，无项目时为空）。
   - `bash`：`env_passthrough = cfg.bash_env_passthrough`、`path_dirs` 来自当前 `PATH`。
   - `SessionOptions` 传 `whitelist = &flags.tools`，保存由 Storage 决定。将 `cfg.read_max_limit()` / `read_whole_read_bytes()` 分别安全转换为 usize / u64。`SEEK_NO_WEBFETCH`、`SEEK_WEBFETCH_ALLOW_HTTP`、`SEEK_NO_WEBSEARCH` 去空白并忽略大小写，仅 `1/true/yes/on` 为真。`SEEK_AUTO_DISTILL` 和 `SEEK_OBSERVE_MAX` 复用 `memory_hook::{auto_distill_enabled_from, observe_max_from}`，同时设置工具与记忆钩子。
   - `AgentConfig`：`max_turns`、`max_tokens`、`auto_continue`、`effort`、`safety_level = cfg.safety_check_level()`、`suggest = !flags.no_suggest && cfg.suggest_reply_enabled() && is_deepseek`。 按 M2 §D2 验证常驻 15 项，按环境加 webfetch，DeepSeek 加 fim_complete、think 和条件 web_search，保存模式加 4 个记忆工具，DeepSeek 保存且提炼启用再加 memory_observe。最多 24 个静态工具。仅 read、grep、list_dir、bash、git、webfetch、web_search经 RepeatGuard。先完成可信 MCP 发现，再校验白名单、冻结 schema 并生成系统提示。
   - 调用 `builder.start_detailed(storage, &cancel_signal).await`：
     - `Err(SessionStartError::UnknownTools(msg))` → 直接写 stderr `"{msg}\n"`（无 `arbitrate:` 前缀），返回退出码 `2`；
     - 其他错误 → 写 stderr `"arbitrate: {err}\n"`，返回退出码 `1`。
   - 将 `runtime.diagnostics` 全部写 stderr。
6. **附件路由与执行**：
   - 先过 `vision::route`（生成 `(text, image_parts)`），再过 `runtime.router.route(&cancel, &text).await`（生成 `(text, file_parts)`）；两者均为带内降级、永不中断启动。
   - 以 `tokio::signal::ctrl_c()` 和 Unix SIGTERM 触发上述取消源。用可取消的输入适配器避免阻塞 current-thread 执行器或退出时等待未结束的 stdin。启动失败、信号、输出失败皆须释放已取得的资源。
   - `runtime.agent.prompt_files(&text, image_parts, file_parts, cancel_signal)` 返回 `Result<mpsc::Receiver<Event>, String>`。在 JSON 模式调用前先输出一次 `agent_start`。启动失败与运行阶段分界在此，D1、缺 key、空提示及白名单错误仅按各自 stdout/stderr 契约退出。
     - **`run_print` 模式**：
       - `Event::MessageDelta { delta, reasoning: false }` → 实时流式写入 stdout 并 flush；
       - `runPrint` 启动时 stderr 提示 tier 与下一切换时间。reasoning 实时写 stderr，工具开始打印名称和截断到 200 的参数，结束打印错误或结果字节数。按上游保留颜色和换行，正文结束 stdout 补换行。
       - 成功时 stderr 输出 `--- arbitrate stats ---`，含 yolo、plan、model、tier、本次 turns/tool calls、首条 delta 延迟、总耗时、累计 prompt/cache hit/miss/ratio、completion、锁定成本和节省 token，仅保存时附会话 ID。失败写 stderr、exit 1，省略成功统计。
     - **`run_json` 模式**：
       - 按 §1.1 定稿 10 类 `JsonLine` 逐事件序列化并 `writeln!` + flush 到 stdout；
       - 6 类隐藏事件直接忽略；
       - 开始行填入 `runtime.agent.model()`，消费内部 `AgentStart` 时不重复输出，覆盖前置 hook 出错而没有内部开始事件的路径。
       - `turn_end` 使用本轮 usage 和调用数。`agent_end` 使用本次 turns/tool calls，token 来自 `runtime.tracker.cumulative()`，包含恢复基线。仅保存时输出 `runtime.id`。复用 Ledger 的 `set_base_locked`、逐轮记录与持久化，CLI 不再重复记账或保存。
       - 运行阶段首个 `ErrorEvent` 或 `prompt_files` 失败或流异常结束且缺少终态发一条 `error`，stderr 诊断且 exit 1。即使 `finish_reason=length` 后有内部 `TurnEnd` / `AgentEnd` 也停止对外投影，禁止再发成功终行或预测。保留 Agent 内部提交与关闭顺序。stdout 写入或 flush 失败取消并报错，不反复写损坏的输出流。
7. **回合结束、预测与优雅清理**：
   - 所有运行路径持续排空有界 rx 至关闭再 `wait_idle().await`，避免消费者提前退出导致挂起。协作取消按实际终态处理，正常 `AgentEnd` 不伪造错误，运行错误按上条处理。覆盖启动即取消、上传中取消、流中取消、输出断开、无终态异常及关停后可重新持锁。
   - 若回合正常成功且未被取消且 `suggest` 启用（按上方 `AgentConfig.suggest`），在可取消的短时限内以可变 runtime调用 `runtime.agent.predict_next(&cancel).await`（内部经 `TurnSink::prediction` 原子落盘 `predicted_next`；超时只触发取消并等待已开始的保存，失败仅写 stderr 警告，不使成功回合失败）。
   - **取得 runtime 后始终**调用 `runtime.shutdown().await`（停止 `bgjob`/`lspclient`/`mcp`/触发 `SessionEnd` hooks 与 `spawn_blocking` checkpoint 清理），将返回警告连同共享 `CheckpointSink` 收集的清理告警一并写 stderr；同时收敛 `opencatalog` 后台刷新句柄。

**验收命令**：
```sh
cargo test --lib --locked cli:: -- -q
cargo test --test m2_headless --test cli_json_ndjson --test cli_plan_resume --locked -- -q
cargo test -p arbitrate-state -p arbitrate-tools -p arbitrate-agent -p arbitrate-llm --locked -- -q
```

---

### Task D3：共享下载器（D3.1 在 D2 前）与 7 个预分发动词（D3.2 在 D2 后）

**文件范围**：
- `src/cli/fetchers.rs`
- `src/cli/subcommands/{mod.rs, session.rs, memory.rs, checkpoint.rs, skill.rs, hooks.rs}`
- `tests/cli_subcommands.rs`、`tests/fixtures/cli-subcommands.json`（修正 4 处与上游源码/单测及 `arbitrate-state` 漂移的测试 fixture 用例，见下）

**统一约束**：所有 7 组子命令逐条核对 [CLI 源码审计](../../cli-source-audit.md) `J1`–`J17` 与 `tests/fixtures/cli-subcommands.json`（其中上游帮助文案中的 `seek` / `~/.seek` / `.seek` 在输出文案中品牌适配为 `arbitrate` / `~/.arbitrate` / `.arbitrate`，命令结构、flag 名称、退出码、流向与错误边界保持一致）。经核对上游源码/测试与 `arbitrate-state`，D3 同步修正 `tests/fixtures/cli-subcommands.json`（属测试 fixture，非冻结资产）中 4 处既有记录漂移：① `undo`/`redo` 无可撤销/重做事件时返回 `NoUndoable`/`NoRedoable` 错误（stderr、exit 1，对齐 `TestCmdUndo_NoEvents` 与 `checkpoint/file.rs`）；② `skill status` 严格遵循 flags-before-positionals（`["skill","status","--json","<name>"]` exit 0，`["skill","status","<name>","--json"]` exit 1，对齐 `query.go:240-255`）；③ `memory add` 同名条目为 upsert（stdout `added "<name>" to project memory`、exit 0，对齐 `memory/project.go:256-299` 与 `memory/project.rs:148-238`）。M2 只实现对应条目，后续阶段条目按 §0 断言 stub。沿用 J3，普通叶命令解析失败或帮助为 stderr / 1，组级无参、help、-h、--help 按各分发器处理。除 export 和明确剥离首个名称的命令外，选项在位置参数前，首个位置参数之后停止解析。逐项断言 stdout、stderr、退出码和落盘效果。全部在 provider 和向导之前调度。

#### D3.1 `fetchers.rs` — `skillmgr` 网络与 Git Fetcher 注入

1. **`HttpTarballFetcher`（实现 `arbitrate_state::skillmgr::TarballFetcher`）**：
   - 生产只允许无凭据 HTTPS，逐跳校验重定向、限制次数与总时限，仅接受 HTTP 200。测试构造器仅将合成 HTTPS 源映射至指定回环 HTTP 替身，保持 state 对源类型的校验，产品入口不暴露放宽选项。
   - 使用 `reqwest::Client`（`rustls-tls`）流式读取响应体，严格执行 `MAX_ARCHIVE_EXTRACTED_BYTES`（32 MiB）下载字节上限，超出立即中止返回 `FetchError`。
   - **零 panic 线程安全**：`TarballFetcher::fetch` 为同步 trait，实现中在独立短生命周期 OS 线程（或非 Tokio worker 线程）上以单线程 Tokio runtime 执行异步下载并 `.join()` 返回结果，确保无论从同步 `skill install` CLI 还是从异步 `spawn_blocking`（`skill_fetch` 工具）调用均绝不触发 `Cannot start a runtime from within a runtime` panic，且零新增 `reqwest/blocking` 或 `rt-multi-thread` 依赖。
2. **`GitSubprocessFetcher`（实现 `arbitrate_state::skillmgr::GitFetcher`）**：
   - 实现 `fetch_repo(&GitFetchRequest)`。按 `internal/skillmgr/git.go` 拆出 `#branch` 或 `#tag`，拒绝空值和选项注入，使用独立参数 `git clone --depth=1 --quiet [--branch <ref>] -- <url> <dest_dir>`，不承诺任意 commit SHA。设置 `GIT_TERMINAL_PROMPT=0`，禁用交互式 askpass，stdin 为 EOF，禁止拼接 shell。沿用上述独立线程并复用 `bgjob::capture_process` 对 clone 和 rev-parse 限时、收集有界输出和回收进程树。
   - 在检出目录执行 `git rev-parse HEAD` 取得 `resolved_commit`。按 `state/skillmgr/stage.rs`，请求 URL 含 fragment，`subpath` 为 None，返回完整 `dest_dir` 作为 `checkout_dir`，让 state 验证根目录及截取子路径。
   - D3.1 在接入 D2 前用 `cargo test --lib --locked cli::fetchers -- -q` 覆盖两种调用上下文、非 200、非法跳转、超限、超时清理，以及临时 bare Git 仓库的非默认分支和 tag。D3.2 加带 subpath 的安装更新、SHA256 不符和越界拒绝。

#### D3.2 7 组子命令精确契约

| 子命令组 | 动词与别名 | 核心契约与特殊规则（J1–J17） |
| --- | --- | --- |
| `session` | `export [id] [-o <file>]`、`help` | `flags_first` 支持两种位置，未知和缺值交给解析器，超过一个 ID 报错。只读 `Store::load` 或 `latest`，取 `LoadOutcome.session` 交给 `arbitrate_surfaces::sessionexport::render`。无输出路径写 stdout，有路径则先拒绝与源文件相同的目标及路径别名，再建父目录并原子写文件。进度摘要仅 stderr，源 JSONL 字节与 mtime 必须不变。 |
| `memory` | `list`/`ls`、`show`/`get`、`search`/`find`、`archive`/`forget`、`add`/`remember`、`help` | J1/J2/J6。未知动词 stdout 帮助、stderr 错误、exit 1。缺必填项、未找到或 `load_read_only` 失败等 UX 错误 stderr / 0。`list [--all] [--archived]`、show、search（空格连接查询）及归档查找用 `load_read_only`，不建空目录；`list --archived` 在 `Ok(None)` 时输出 `"no archived entries"`（exit 0），但 `load_archived()` I/O 或解析错误返回 exit 1（对齐 `memorycli.go:109-111`）。`archive -reason x name` 用 x，`archive name -reason x` 忽略后续参数且显式传 `manual archive`。archive 解析失败含帮助和缺值输出 usage，exit 0。add 先剥离名称，再解析必填 tagline/content 和可选 tags（同名条目 upsert，exit 0）。其余解析按 J3。 |
| `checkpoint` + `undo` / `redo` | `list`/`ls`、`restore`、`prune`、`help` 及顶层 undo/redo | 按 `--session` 或 `Store::latest` 只读选择会话，用保存的 cwd（空时才回退当前目录）定位 checkpoint，命令退出不清理。list 文本按 turn 升序、UTC 格式 `YYYY-MM-DD HH:MM:SS`（D05 无时区依赖），`--json` 为 JSONL，空时零行。restore 支持 `--dry-run`、`--force`、正整数或 last/latest/`-- -1` 表示最近，裸 `-1` 解析失败。prune 必填 `--before`，接受 RFC3339 或 UTC 午夜 YYYY-MM-DD。undo/redo 支持 `-n`（有符号解析，`<= 0` 钳位为 `1`）、`--force` 和可选路径绝对化，无事件返回 `NoUndoable`/`NoRedoable` 错误 exit 1，部分结果先输出再报告错误。 |
| `skill` | `install`、`uninstall`/`remove`/`rm`、`update`、`list`/`ls`、`status`、`stats`、`create`/`new`、`drafts`、`help` | install 支持 `--type`（自动、local、git、https）、name/force/project/subpath/sha256，接 D3.1。uninstall 的 `--keep-stats` 默认 true，仅解析。update 的 `--all` 与名称互斥，报告部分失败。统一跨平台层级分类 `source_label(skill, user_skills_dir, project_skills_dir)`（`SkillType::Builtin` → `"builtin"`，否则以 `Path::starts_with` 判 `user_skills_dir` → `"user"`、`project_skills_dir` → `"project"`，其余 `"other"`），用于 `list --source` 与 `stats --idle`（文本与 `--json` 均输出短标签，禁止用 `/` 子串匹配以免 Windows 失效）。status 要求 `--json` 在 `<name>` 前且仅一个名称。create 剥离首个名称后解析必填 description 和 project/into。stats 与 drafts 见下。 |
| `hooks` | `list`/`ls`、`check`、`trust`、`audit`、`help` | 未知动词 stdout 帮助、stderr 错误、exit 1。J6 的 UX 错误 stderr / 0。`list [--by-name]` 和 `check --event <e> [--tool <t>]` 在 CLI 的 current-thread Tokio runtime 上通过 `ProjectGate::load_hooks` + `BashSyntaxChecker::default()` 无提示加载，未信任项目警告跳过。check 只报告匹配，不运行 hook；对 `pre_tool`/`post_tool` 当 `--tool` 为空时跳过全部 hook（含通配符 `*`，对齐 `hookscli.go:210-213`）。audit 以 `--since`（`<= 0` 置 `None`）、`--tool`、`--denied`、`--limit` 组装 `AuditQuery`（先过滤再取末 N 条，最新优先，未设或非正 limit 不限条数），并区分日志空/缺失（`read()` 为空 → `"no audit entries"`）与日志非空但无匹配（`"no matching audit entries"`）。 |

- `skill stats` 默认 `--top 10`、`--since 720h`，支持 `--distill`、`--idle` 和 `--json`。显式 idle 必须为正，不与显式 top、since 或 true 的 distill 并用。`idle_skills` 返回行须经 `source_label` 映射为短层级标签后再渲染表格或 `--json`。按 `query.go` 分别验证普通汇总、提炼漏斗、闲置列表及各自 JSON 和空结果。和 hooks since 共用时长解析，覆盖组合单位、零值与非法输入。
- J4 的 `skill drafts` 仅专门分发 show、approve、reject 和 rm（reject 别名）。approve 支持互斥的 project/user 及 force。show 暂无 M3 相似度，但仍须经 `arbitrate_state::skill::parse` 校验草稿 `SKILL.md` 可解析（损坏草稿返回错误 exit 1，对齐 `drafts.go:198-203`）。help、list 和未知位置参数均落入列表解析，正常 exit 0。对比 `drafts --json` 与 `drafts list --json`。
- J11 的 `hooks trust` 无参列出信任记录并区分资源域。跟踪 `--reset` 是否显式设置，末尾缺值为解析错误 exit 1。显式空值取当前项目，PATH 取指定项目，用 `reset(Scope::Hooks, project)`，保留独立 MCP 授权。`--reset all` 按 `hookscli.go` 的 ResetAll 和 M2.3 共享库契约调用 `TrustStore::reset_all` 一次，明确提示并验证全库两域清空。不得增加 `--scope`。

**验收命令**：
```sh
cargo test --test cli_subcommands --locked -- -q
cargo test --lib --locked cli:: -- -q
```

---

### Task D4（M2.5）：Linux musl 静态二进制 CI 升级与 M2 全阶段验收

**文件范围**：
- `.github/workflows/ci.yml`
- `tests/m2_acceptance.rs`、`tests/cli_{session_nosave,checkpoint,tools_whitelist,install}.rs`、`tests/cli_contract.rs`。可复用既有测试模块和 `tests/support/`，以表 1 场景为单位记录实际用例名
- `docs/archive/m2-plan7-cli-acceptance/README.md`（CI 三平台通过后填写实现 SHA 与结果）
- `docs/MIGRATION.md`、`docs/deferred.md`、`docs/plans/m2-headless-agent.md`（仅回写实际接口）、`docs/seek-rust-rewrite-plan.md`（M2 收口状态更新）

**核心交付**：

1. **`.github/workflows/ci.yml` Linux musl 静态单二进制门禁升级**：
   - 在当前 Linux job 中保留 `cargo check --workspace --locked --target x86_64-unknown-linux-musl`（保持对 `arbitrate-tui`/`mcp-mock` 等 workspace 成员的 musl 检查覆盖），并在其后新增产品二进制静态构建与校验：
     ```sh
      set -euo pipefail
      cargo check --workspace --locked --target x86_64-unknown-linux-musl
      cargo build --bin arbitrate --locked --target x86_64-unknown-linux-musl
      binary=target/x86_64-unknown-linux-musl/debug/arbitrate
      segments=$(readelf -lW "$binary")
      dynamic=$(readelf -dW "$binary")
      [[ "$segments" != *INTERP* && "$dynamic" != *"(NEEDED)"* ]]
      version=$("$binary" -version)
      [[ "$version" == "arbitrate 0.1.0" ]]
     ```
   - 使用 Bash，保留安装 musl-tools 和 Rust target 的步骤。保留三平台 fmt、Clippy、workspace 测试（dependency_graph 内检查默认及 all-features）、Windows 原生 `cargo build --workspace --locked` 与 Linux `cargo deny --workspace --locked check`。分别记录本地平台、交叉检查及实现 SHA 对应的原生 CI 结果。
2. **M2.5 联合验收**。沿用 [测试矩阵](../../m2-test-matrix.md) 表 1 原编号。以 Rust 临时目录、独立环境及回环替身构造输入，由契约推导断言，禁止采集上游输出或改写冻结 fixture。下列 state/tools/agent 单测在 workspace 门禁复用，缺口由 D4 补齐，CLI 场景进入本节文件或 D1–D3 的专测。
   - `#1` 新建首行、独占写锁（含两进程争用）、完成消息 append、TurnEnd 原子重写和重启。用真实 CLI 验证显式 resume 优先、模型与 yolo/plan/effort 继承、累计 usage/锁定成本恢复及 agent_end。核对 ledger 与出站消息，图片和文档按名真实重物化。
   - `#2` `-continue` 选更新时间最近者，`-list` 含空集、损坏告警和格式。`tests/cli_session_nosave.rs` 在隔离环境下运行三目录快照验证（`$SEEK_HOME`、`SEEK_SESSIONS_DIR`、`<canonical_project>/.arbitrate`），消除 D10 假通过盲区：
     - **OpenCode 双基线（A/B）**：真实 CLI 调度器注入目录及推理回环客户端，启用 OpenCode，须在推理返回前观察到目录 mock HTTP 的真实刷新请求：
       - A 初始三目录不存在，前后快照全为 None。
       - B 预置带未提交残尾的会话、记忆、已过 fresh 仍 usable 的目录缓存、项目 hooks/MCP 及各自准确的哈希授权。无盘 resume 只读已提交前缀，验证缓存已安装、hook 注入到达出站请求、MCP 已连接且工具可见、历史和通用车道附件降级分支确实执行。退出后整树与逐文件字节不变，包含尾段、记忆、信任库、审计、项目标识、统计与缓存。
     - **DeepSeek（`deepseek-flash`）无盘附件双基线（A/B）**：同一调度器注入 DeepSeek 回环客户端并携带真实 PNG 与文档引用，正例断言出站请求包含内联 `data:image/png;base64,...`（`vision.rs` 无盘分支真实执行）且提示包含 `[file: <name> — 资产库不可用]`（`fileroute.rs` `assets == None` 分支真实执行），退出后三目录快照仍全为 None（A）或字节零改动（B）。
   - `#3` memory/soul 写入、衰减归档、固定条目和重启加载，覆盖内容上限、只读缺失零创建。dream 留 M5。
   - `#4` 临时 Git 项目与文件快照，验证每轮触发、退出清理和 keep 两态、restore 干跑与脏树拒绝、prune、undo/redo 冲突和部分结果。
   - `#5` 真实 `-plan -p` 拒写，propose 无交互留在分析态。Rust 注入审批覆盖批准、批量批准、调整、取消、临时预批清理与快照。用 `tests/cli_plan_resume.rs` 驱动已提交的批准、调整、取消、损坏批准各与同批孤儿并存，后三者先建旧执行态，覆盖歧义 ID、未提交尾段、快照更改、显式 `-plan`、Yolo 下分析门禁、恢复执行与步骤推进。首次修复与再次重开决定相同，无盘同类输入只读，修复保存失败不得续作。
   - `#6` 非法首行、未知版本、提交计数越界、提交区损坏、完整或截断残尾。对比严格加载、分页、只读恢复和持锁恢复四入口，验证锁冲突、仅补空内容时需保存、不安全修复拒绝。
   - `#7` 图片 32 MiB、文档 100 MiB 边界，路径穿越与反斜杠拒绝，原子写失败保留原件并清理临时文件。验证图片尺寸/降级、无盘瞬态图片、文档预上传与解析费、缺失资产带内降级。
   - `#8` 项目规范路径、别名与隔离。移动项目后 memory 由项目标记稳定定位，assets/plans/checkpoints 仍属路径哈希域。放置旧目录哨兵验证无回退，不引入旧数据解析。
   - `#9` 复用 Preference × Workflow 九组合及进程替身，阶段禁令命令零启动，仅作字符串输入。验证拒绝作为工具结果、memory_recall 串行且保序。子代理留 M4。
   - `#10` 按 D2.6 验证工具条件裁剪、重复保护、白名单与恢复警告。M4 四名逐一要求 exit 2、裸两行错误，帮助及请求无保留工具，MCP NoPrefix 冲突加前缀。用 `mcp-mock` 验证提示优先级、乱序发现、跨启动 schema 稳定与跨轮字节一致，覆盖读写分区、结果保序及流式工具不为只读。
   - `#11` 复用 Rust mock provider 提炼、解析、写记忆和重启读取，state 无 provider 依赖。
   - `#12` 无 key 的 install 短路及 D1 全部替身分支。Windows 真实进程只测不会进入安装的短路组合。
3. **其余阶段门禁**，由 `tests/m2_acceptance.rs` 汇合 D0–D3 实测。
   - `tests/cli_contract.rs` 保留结构检查并结合两份 fixture 驱动真实二进制，覆盖各组、叶帮助与错误、短路冲突、全部阶段 stub、D3.2 的 flag 顺序与退出码。子命令覆盖 Git 安装更新、导出同路径及别名拒绝。HTTP tarball 通过 Rust 注入测试。核对 sysprompt、诊断、帮助和命令品牌，复跑冻结资产与事件 fixture 检查。
   - 对照表 2 的 15 种内部事件与表 3 的 10 种公开投影，以真实 `arbitrate -p … -json` 覆盖文本、推理、工具成功与失败、权限拒绝、计划、截断和致命错误。DeepSeek 专属 think 的 `tool_delta` 用同一 CLI 调度与输出路径注入回环服务，补齐全部 10 类。逐行检查顺序、字段类型、UTF-8 字节数、控制字符转义、所有零值省略、隐藏事件、stderr 与退出码。纯文本验证 D2.6 的进度、统计和换行。
   - 按 D2.1 全七车道验证凭据、端点、默认模型、匿名请求头及附件降级原文。断言 DeepSeek 显式上限优先、max effort 默认 65536，通用 run_turn/summarise 显式正值或 16384。OpenCode 验证关闭、热缓存、过期、取消及发布收尾，保存与无盘均跨请求使用稳定非空 `x-opencode-session`。真实产品子进程用显式 compatible 或 OpenCode 回环（产品子进程显式禁用目录刷新），固定生产地址的车道用同一 CLI 调度器注入回环构造器，禁止真实外连。
   - 对照开启和 `-no-suggest`，正常终态预测非空后再次原子保存。用独立 Rust 测试进程复用 CLI 调度及注入式 DeepSeek，重启 resume 不匹配输入验证先注入 `[calibration]` 后清理，wire 无 predicted_next，仅保留带工具调用的 reasoning_content，原历史不变。分别覆盖 `-no-suggest` 和 `suggest_reply=false`，关闭时零侧调用、零校准。
   - 通过可注入终端状态和脚本化输入验证 TTY 文本两域分别批准和拒绝、哈希失配、非 TTY/管道/JSON/无盘未授权零项目进程、用户配置继续有效。覆盖 shell hook 环境与审计、pre_tool 非零/超时/启动失败否决，三平台 sandbox 能力及 Linux 双重拒绝，webfetch 每跳 IP 固定和默认禁代理。信号和正常退出均验证 bgjob、monitor、LSP、MCP 收尾及写者锁释放。
4. **可选手工在线冒烟（不进 CI，D20）**：
   - 提供 `#[ignore]` 测试 `live_deepseek_smoke`，双门控 `SEEK_SMOKE=1` + `DEEPSEEK_API_KEY`，明确标明仅限人工本地验证，未实测绝不宣称已验证。

**验收命令**：
```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
cargo test --workspace --all-features --locked --test dependency_graph -- -q
```

---

## 4. 上游测试锚点 → Rust 测试映射表

### 4.1 顶层 CLI、`-json`、`-tools`、Provider、Setup、Vision、Trust

| 上游 Go 测试文件与用例 | 覆盖行为 | Rust 测试落点 | 已知差异 / 备注 |
| --- | --- | --- | --- |
| `cmd/seek/json_test.go`: `TestRunJSON_PlainTextTurn`, `TestRunJSON_ReasoningDelta`, `TestRunJSON_ToolCallSuccess`, `TestRunJSON_ToolCallError`, `TestRunJSON_OutputIsValidJSONL`, `TestRunJSON_AgentStartCarriesModel`, `TestRunJSON_ModelOmittedWhenEmpty`, `TestRunJSON_AgentEndHasCumulativeTokens`, `TestRunJSON_ContextCancel`, `TestRunJSON_ErrorEvent` | 10 类公开 NDJSON 字段、`omitempty`、6 类隐藏事件过滤、错误兜底 | `src/cli/json_out.rs` 单元测试 + `tests/cli_json_ndjson.rs` + `tests/m2_acceptance.rs` | 按字段集合、类型、值和事件顺序断言，补测 tool_delta、恢复累计、无盘省略、截断和取消；同步回填 `docs/m2-test-matrix.md` 表 3 |
| `cmd/seek/tools_flag_test.go`: `TestParseToolsFlag`, `TestApplyToolsWhitelist_FiltersAndRecords`, `TestApplyToolsWhitelist_EmptyKeepsFullRegistry`, `TestApplyToolsWhitelist_UnknownNameErrToolsUsage`, `TestApplyToolsWhitelist_NoSaveSessionNilIsFine`, `TestApplyToolsWhitelist_ResumeWarnsOnChangedSet`, `TestApplyToolsWhitelist_ResumeSameSetNoWarning`, `TestApplyToolsWhitelist_ResumeLegacySessionNoRecord` 及 `TestToolsFlagE2E_*` | `-tools` 去重/空值/未知名 exit 2 无前缀/恢复变更警告/保留名拒绝 | `crates/arbitrate-agent/src/session.rs` + `tests/cli_tools_whitelist.rs` + `tests/m2_acceptance.rs` | 额外锁定 M4 4 保留名 exit 2（D15） |
| `cmd/seek/main_test.go`: `TestBuildProvider_GLM`、`TestGLMEndpoint_Precedence`、`TestBuildProvider_OpenCode`、`TestOpenCodeEndpoint_Precedence`、`TestInitOpenCatalog_OffKeepsBaseline`、`TestInitOpenCatalog_UsesFreshCache` | 7 车道 key/base_url 优先级、默认模型、compatible 空 key 无 `Authorization` | `src/cli/provider.rs` 单元测试 + `tests/m2_acceptance.rs` | 端点 URL 与 `DECISIONS.md` D06 对齐 |
| `cmd/seek/envgate_test.go`: `TestEnvBoolTrue_RecognisesTruthyValues`, `TestEnvBoolTrue_RecognisesFalsyValues`, `TestEnvBoolTrue_TrimsWhitespace` | `SEEK_NO_WEBFETCH` / `SEEK_WEBFETCH_ALLOW_HTTP` / `SEEK_NO_WEBSEARCH` / `SEEK_AUTO_DISTILL` 的独立规则及 `SEEK_OBSERVE_MAX` 边界 | `src/cli/headless.rs` 单元测试 | 保持 `SEEK_*` 环境变量名（D01/D18） |
| `cmd/seek/pathprompt_test.go`: `TestWillUseTUI`, `TestRunInstall_nonWindows` | `-install` 非 Windows 报错退出 1；Windows `pathop` 注入含 `ProcessPathUpdate` 部分成功 | `src/cli/install.rs` + `tests/cli_contract.rs` | M2 无 TUI 交互弹窗（延后 M3） |
| `cmd/seek/setup_test.go`: `TestPromptProvider_*`, `TestPromptAPIKey_*`, `TestEnvVarFor_KnownProviders` | 首次引导向导数字/名称/大小写/空行重试/EOF 中止 | `src/cli/setup.rs` 单元测试 | 仅 TTY 允许触发；配置写 `~/.arbitrate/config.json` |
| `cmd/seek/visioninput_test.go`: `TestVisionMarker_Family`, `TestVisionRouter_Route`, `TestVisionRouter_Degradations`, `TestVisionRouter_NeverErrors`, `TestHumanBytes` | `[image: ...]` 标记族、PNG/JPEG/GIF 尺寸头解析、降级永不报错 | `src/cli/vision.rs` 单元测试 | 额外增加 `--no-save` 零写盘验证（D10） |
| `cmd/seek/hooks_trust_test.go`: `TestStdinTrustPrompt_NoTTY_AlwaysRefuses`, `TestStdinTrustPrompt_TTY_AcceptsY`, `TestStdinTrustPrompt_TTY_AcceptsYesAnyCase`, `TestStdinTrustPrompt_TTY_RefusesOnBlank`, `TestStdinTrustPrompt_TTY_RefusesOnN`, `TestStdinTrustPrompt_TTY_RefusesOnEOF` | TTY/非 TTY 信任提示与默认拒绝 | `src/cli/trust.rs` 单元测试 | Rust 额外覆盖 `Scope::Mcp` 与 `-json`/`--no-save` 强制拒绝（D12） |
| `cmd/seek/fileresolve_test.go` 的 `TestFileResolver_NilClientDegradesNotPanics`、`TestFileAssetsLoader_RoundTrip` | 文件重物化、无客户端时保留可用 file_id，缺失时带内降级 | `tests/m2_headless.rs`、`tests/m2_acceptance.rs` | 无盘禁写，通用车道遵循 D16 |
| `cmd/seek/main.go` 的 `resolvePrompt`、`printSessionList`、`runPrint`、`runJSON` 及 CLI 审计 §1 | 提示词、短路、会话与输出流 | `tests/cli_contract.rs`、`tests/m2_headless.rs`、`tests/cli_json_ndjson.rs` | Plan 5 B2-S1 重放转 `tests/cli_plan_resume.rs`，M2 持久化按 D04、D08、D10 |
| 本地 `docs/prd/archive/feature-{checkpoint,suggested-reply,vision}.md` 与 `docs/prd/feature-plan-mode.md` | SessionEnd 文件清理、预测开关、图像标记、计划审批 | D0、D2.4、D2.6、D4 表 1 #4/#5/#7 及侧信道对照 | 模型名和线格式按锁定源码，恢复和无盘边界按 M2 §D2 与 Plan 5 B2-S1 |

### 4.2 7 组预分发动词子命令

| 上游 Go 测试文件与锚点 | 覆盖行为 | Rust 测试落点 | 已知差异 / 备注 |
| --- | --- | --- | --- |
| `internal/sessioncli/sessioncli_test.go`: `TestExport_Stdout_DoesNotModifySessionFile`, `TestExport_ToFile`, `TestExport_DefaultLatestSession`, `TestExport_FlagOrders`, `TestExport_UnwritableOutPath` | `session export` 源 `.jsonl` 字节/mtime 不变、`-o` 写文件不写 stdout、默认最新会话、`flagsFirst` | `src/cli/subcommands/session.rs` + `tests/cli_subcommands.rs` | 标题适配为 `# arbitrate session <id>` |
| `internal/memorycli/memorycli_test.go`: `TestMemoryCLI_Help`, `TestMemoryCLI_EmptyArgsShowsHelp`, `TestMemoryCLI_UnknownVerb`, `TestMemoryCLI_AddAndList`, `TestMemoryCLI_AddMissingRequiredFields`, `TestMemoryCLI_Show`, `TestMemoryCLI_ShowNonexistent`, `TestMemoryCLI_Archive`, `TestMemoryCLI_ListArchived`, `TestMemoryCLI_Search` | 全部动词、J1/J2/J6 退出码规则、只读零建目录 | `src/cli/subcommands/memory.rs` + `tests/cli_subcommands.rs` | 品牌适配，不兼容旧 `.seek` |
| `internal/checkpointcli/checkpointcli_test.go`: `TestRun_Help`, `TestRun_UnknownSubcommand`, `TestCmdList_EmptySession`, `TestCmdList_JSON`, `TestParseBefore`, `TestParseTurnArg`, `TestIntegration_RealGit`, `TestCmdRestore_NonGitRepo`, `TestCmdUndo_NoEvents` | `checkpoint` + `undo`/`redo`、JSONL 列表、日期与 turn 解析 | `src/cli/subcommands/checkpoint.rs` + `tests/cli_subcommands.rs` | 纯 `std` RFC3339/`YYYY-MM-DD` 解析 |
| `internal/skillcli/skillcli_test.go`: `TestSkillCmd_Help`, `TestSkillCmd_UnknownSubcommand`, `TestSkillCmd_Install_HappyPath`, `TestSkillCmd_Install_RequiresSource`, `TestSkillCmd_Install_NameOverride`, `TestSkillCmd_Install_BadType`，`query_test.go` 的 `TestSkillCmd_Stats_Idle_FlagConflicts` / `TestSkillCmd_Stats_DistillFunnelReport`，`drafts_test.go` 的 `TestSkillDrafts_JSON` / `TestSkillDrafts_ApproveFlagConflict` / `TestSkillDrafts_Rm`，`skillcli_test.go` 的 `TestSkillCmd_Create_HappyPath` / `TestSkillCmd_Create_RefusesExisting` | 8 动词（含 `drafts` J4 无 help）、`--idle` 冲突、`TarballFetcher`/`GitFetcher` 注入 | `src/cli/subcommands/skill.rs` + `tests/cli_subcommands.rs` | `sourceLabel` 适配 `.arbitrate`；`drafts show` 无 M3 相似度 |
| `internal/hookscli/hookscli_test.go`: `TestRun_Help`, `TestRun_UnknownVerb`, `TestRun_ListNoHooks`, `TestRun_ListUserHooks`, `TestRun_CheckEventTool`, `TestRun_CheckDoesNotExecute`, `TestRun_TrustList_EmptyByDefault`, `TestRun_TrustResetAll`, `TestRun_AuditEmpty`, `TestRun_AuditFilterDenied` | `list`/`check` 干跑不执行/`trust` J11 `--reset` 规则/`audit` | `src/cli/subcommands/hooks.rs` + `tests/cli_subcommands.rs` | Rust `TrustStore` 单项目仅重置 Hooks，all 清空共享信任库 |

---

## 5. 风险、缓解与收口流程

| 风险 | 缓解措施 |
| --- | --- |
| `TarballFetcher::fetch` 为同步 trait，在异步工具 `skill_fetch` 内部若直接嵌套 Tokio runtime 会 panic | `HttpTarballFetcher` 在独立短生命周期 OS 线程中运行单线程 Tokio runtime 下载，零嵌套 runtime panic、零额外 crate 依赖 |
| Linux musl 静态构建可能因间接依赖引入 glibc/dynamic symbol 或链接器参数导致 `PT_INTERP` 残留 | 按 D05 检查直接及传递依赖；在 CI 中直接执行 `readelf -l`/`readelf -d` 门禁检查并实跑 `-version` |
| Windows 平台 `current_exe()` / PATH / 临时目录规范化路径与 Unix 行为差异 | `install::run_install_with` 注入 `WindowsBackend` 三平台单测；全部路径经 `canonical_project_root`（D07）；提交后经三平台原生 CI（Linux/macOS/Windows）全量验证 |
| `--no-save` 假通过（分支被静默跳过而未触发 hooks/MCP/OpenCode） | 严格按 D10 编写「初始不存在」+「预置可信数据正例执行」双基线 `snapshot_tree` 验收测试 |
| 历史 Plan 2 `session.rs:365` Linux `flock`-fork 偶发抖动 | 验收中若遇非本计划改动引起的已知测试抖动，须记录原始 CI job 日志并核对与本次 diff 无关，绝不绕过 CI 门禁 |

### 交付与合并收口流程（遵循 `AGENTS.md`）

1. 计划经评审冻结后，从已同步 `main` 切出 `feat/m2-plan7-cli-acceptance`。
2. 按 `D0 → D1 → D3.1 → D2 → D3.2 → D4` 顺序 TDD 实施，每批提交前跑受影响 crate 定向测试。
3. 本地运行全量门禁（`fmt` + `clippy --workspace --locked -- -D warnings` + `cargo test --workspace --locked -- -q` + `--all-features dependency_graph`）。
4. 推送功能分支，等待 Linux（含新升级的 musl 静态二进制构建 + ELF 静态校验 + `-version` 冒烟）、macOS、Windows 三平台原生 CI 全绿。
5. 三平台 CI 通过后，在功能分支的 `docs/MIGRATION.md` §3 标记「CI 已通过（待合并，实现 SHA …）」。同 PR 按实际公开接口变化回写 M2 §3，按 AGENTS.md 将本计划与实际 Rust 覆盖记录相对链接至归档，补写归档记录 `docs/archive/m2-plan7-cli-acceptance/README.md` 并同步更新 `docs/MIGRATION.md`、`docs/deferred.md`、`docs/seek-rust-rewrite-plan.md`（M2 里程碑收口），再次推送等待 CI 通过后创建目标为 `main` 的 PR，评审合并后同步本地 `main` 并清理功能分支。

## Review Status

- 状态：已通过（已冻结）
- 计划基线：r3，2026-12-15。冻结时正文 SHA-256 为 `75dde7186744e129d4b44ead1a99613c32e4140dee36783849a36d5ba71e8556`（从标题到 §5 末行，含该行 LF，排除本节及前置空行）。后续核对排除实施覆盖、执行结果、进度标记及不改变要求的排版调整。按 D0 将表格等义移入矩阵时对照字段和用例核验。
- 本次阶段：增量评审
- 常规预算：完整评审 3/3，首次增量评审 2/2
- 后续阶段及本次实际轮次：无后续阶段。本次首次增量评审共 2 轮：第 1 轮在继承完整评审（r2）基础上独立深查 D0–D4，发现并集中修正 9 项 P1（`P7-07`–`P7-15`）及 5 项关联 P2；第 2 轮独立复核全部修正项、跨节引用与真实源码/fixture 一致性，无新增 P0/P1。
- 评审基线：总纲重写边界、M2 §M2.4–M2.5 及 §3–4、CLI 审计与两份 fixture、M2 Schema 和测试矩阵、D01–D20。Rust `92c167e23c2d4f898b01349c3d677aee489d58ec`，本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`，源码、同包测试与 PRD 路径见 §4。
- 功能覆盖：§0 记录阶段归属，§1、§3 D0–D4 与 §4 将锁定行为映射到 Rust 用例。恢复遵循 Plan 5 B2-S1，目录刷新、信任和持久化按 M2 §4 和 D08–D12。M3–M5 延后入口见 §0。
- 完整评审覆盖及复核：已完成（r2 完整评审 3 轮 + r3 首次增量评审 2 轮复核）。核对行为和异常、依赖方向与无 Go 交付、旧数据隔离、品牌及冻结资产、任务前置关系、生产接线、离线测试和三平台门禁。仅静态核查，未构建、运行测试或提交。
- 已解决 P0/P1：
  - P7-01（P0）末批孤儿可能连带删除已配对计划决定。依据 `session/model.rs`、`session/store.rs`、`plan/reconstruct.rs` 与 B2-S1 修正 §1.2、D2.6、D4 #1/#5/#6。复核持锁保存、只读副本、显式分析态与再次重开路径一致。
  - P7-02（P1）入口与子命令行为偏差。依据 `cmd/seek/{main,pathprompt,setup}.go`、五组 CLI 包和审计 J1–J17 修正 D1、D2.3、D3.2 和 §4。复核调度、帮助、参数顺序、退出码、PATH 替身和导出保护。
  - P7-03（P1）七车道默认值、端点、目录刷新与无盘分支。按 `main.go:3780–4053`、M2 §D2、`opencatalog/catalogue.rs` 和 `SessionBuilder` 修正 D2.1–D2.6、D4 #2。复核取消边界、双域信任、附件与双基线实际请求。
  - P7-04（P1）检查点重复接线、装配先后和 Git 引用处理。依据 `snapshotter.rs`、`checkpoint/snapshot.rs`、`skillmgr/stage.rs` 和 `internal/skillmgr/git.go` 修正 D0、D3.1、§5。复核效果许可、退出清理及先交付共享下载器。
  - P7-05（P1）公开事件时序、错误终态及统计口径。按 `main.go:2644–2900`、`json_test.go`、`agent.rs` 和 `agent/dispatch.rs` 修正 §1.1、D2.6 和 §4。核对 15 种内部事件、10 类投影、6 类隐藏及 stderr 隔离。
  - P7-06（P1）矩阵错位、无效的多过滤器命令、离线注入及 ELF 误通过。按矩阵表 1–3 和 `ci.yml` 修正 D0–D4，逐项核对 #1–#12、平台分工和失败传播。
  - P7-07（P1）`tests/fixtures/cli-subcommands.json` 含 4 处与上游源码/测试及 `arbitrate-state` 漂移的用例（`undo`/`redo` 空状态、`skill status` 标志后置、`memory add` 重名 upsert）。依据 `checkpointcli_test.go:155–166`、`checkpoint/file.rs:463–541`、`skillcli/query.go:240–255`、`memory/project.go:256–299`、`memory/project.rs:148–238` 修正 D3 文件范围、统一约束与 D3.2，第 2 轮核对 `tests/cli_contract.rs` 不硬编码该 4 项，通过。
  - P7-08（P1）`hooks audit` 仅凭 `AuditLog::query` 空结果无法区分 `"no audit entries"` 与 `"no matching audit entries"`，且需将 `--since <= 0` 置 `None`。依据 `hooksconfig/audit.rs:98,129–141` 与 `hookscli.go:319–350` 修正 D3.2 `hooks` 行，第 2 轮确认 `AuditLog::read` 存在且语义闭环，通过。
  - P7-09（P1）`-dream-write` 单独传入被误列为 M5 stub 触发器。依据 `cmd/seek/main.go:978,1243–1248`、`pathprompt.go:16–18` 与 `docs/plans/m2-headless-agent.md:54` 修正 §0 与 D1 第 2.8 条，第 2 轮核对全篇及 `cli-contract.json` 一致，通过。
  - P7-10（P1）`skill list --source` 与 `skill stats --idle` 未做跨平台短层级标签映射（Windows 路径分隔符及 `IdleSkillRow.source` 原始路径问题）。依据 `skillstats.rs:379–414`、`skill.rs:298–370` 与 `skillcli/query.go:118–133,572–636` 修正 D3.2 `skill` 行与 `skill stats` 段，第 2 轮复核 `Path::starts_with` 无 macOS/Windows 失配，通过。
  - P7-11（P1）`SessionRuntime::shutdown` 无法从返回 `()` 的 `CheckpointManager::on_session_end()` 接出警告且同步清理阻塞执行器。依据 `checkpoint/snapshot.rs:302–322`、`checkpoint.rs:77–92`、`agent.rs:65,187` 修正 §1.2 #3、D0 与 D2.6 #5/#7（经 `spawn_blocking` 调用并由调用方共享 `CheckpointSink` 收集告警输出 stderr），第 2 轮确认 `Send + Sync + 'static` 与锁释放顺序正确，通过。
  - P7-12（P1）`tests/cli_session_nosave.rs`（D4 #2）仅跑 OpenCode 会导致无盘图片与文档分支假通过，且 `imgrefs::detect` 强耦合进程 CWD。依据 `deepseek/vision.rs:13–24`、`fileroute.rs:55–93`、`imgrefs.rs:38–57` 与 D10，修正 §2、D0（`imgrefs::detect_with`）、D2.4（`!asset.is_empty() || !url.is_empty()`）及 D4 #2（补齐 DeepSeek `deepseek-flash` 无盘附件双基线），第 2 轮复核无死角，通过。
  - P7-13（P1）`store.create` 早于 `SessionBuilder::start_detailed` 会在 `-tools` exit 2 或启动取消时残留 0-turn 孤儿 `.jsonl`/`.lock`。依据 `session/store.rs:143–185`、`session.rs:184–319` 与 `main.go:1389,2679` 修正 §1.2 #4（新增 `Storage::Create { store, session }`）、D0、D2.6 #2/#5，第 2 轮确认 `Session` 字段可见且 Line 1 元数据完整，通过。
  - P7-14（P1）`SessionBuilder::start_detailed` 在 `load_hooks`/`load_mcp`、`DiscoveryError::Cancelled` 及 `assemble_session` 与 `notify_session_start` 间存在取消缺口。依据 `session.rs:244–388`、`tools/session.rs:199,236,254–261` 修正 §1.2 #4 与 D2.5（落实五处取消守卫与 `trust.rs` 入口早退），第 2 轮复核全部资源路径可回收，通过。
  - P7-15（P1）`Catalogue` 可取消刷新未锁定签名与 `CatalogError` 边界。依据 `opencatalog.rs:90–107` 与 `catalogue.rs:55–71` 在 D2.2 #3 锁定 `refresh_until -> Result<Option<usize>, CatalogError>`（不改 `CatalogError` 与 `opencatalog.rs`），第 2 轮确认 `Send`/取消安全与发布收尾，通过。
- 未解决 P0/P1：无
- 延后 P2：无（本次顺带识别的 5 项低成本 P2——`hooks list`/`check` runtime 与空 `--tool`、`install` 非 Windows 替身 `;` 校验、`drafts show`/`memory list --archived`/`undo` `-n`/UTC 展示、`setup` 配置读错返回 `false`、`Cargo.toml` 去重与 CI 保留 `cargo check --workspace` musl——均已合入 r3 并在第 2 轮复核通过）
- 最终开工结论：具备开工条件。获准实施后从 D0 文档门禁开始，回填矩阵表 3 后才进入代码开发。

## 实施覆盖记录

对应 §4 的本地源码与测试锚点，按[测试矩阵](../../m2-test-matrix.md)表 1 编号核验。表 2 内部事件继续由 `event_fixtures` 和 `events_coverage` 验证，表 3 已在 D0 定稿。

| 场景 | 可复核的 Rust 证据 |
| --- | --- |
| #1、#6 会话发布与修复 | `m2_acceptance::restart_uses_latest_or_explicit_session_and_preserves_locked_cost`、`writer_contention_never_falls_back_to_a_fresh_session`，配合 state 原有 JSONL 加载、分页、残尾与锁测试。`cli_plan_resume` 覆盖仅调用列表变化、空工具内容、持锁保存失败与重开。 |
| #2 无盘与授权 | `cli_session_nosave` 用隔离子进程核验 OpenCode 和 DeepSeek 双基线、目录刷新、精确哈希授权、用户配置及双域 TTY。只读恢复排除残尾，前后比较三个目录树及文件字节。 |
| #3、#8、#11 记忆与项目域 | 复用 state 的 memory、soul、项目标识与迁移边界测试和 agent 的 distill、memory_hook。`cli_subcommands` 增加真实增改、查询、归档与只读缺失路径。 |
| #4 检查点 | `cli_checkpoint` 验证 Git 列表、干跑、恢复、清理及文件 undo/redo。`session_runtime` 验证退出清理在持锁期完成。 |
| #5、#9 计划与权限 | `cli_plan_resume::selective_repair_preserves_plan_decisions_across_reopens_and_no_save`、`explicit_plan_over_approved_resume_blocks_yolo_writes` 及 `cli_json_ndjson` 覆盖分析态、拒写、无交互提案和普通权限拒绝。复用工具策略组合与 agent 调度测试。 |
| #7 附件 | `cli_saved_assets` 验证持久化、删除源文件后重启、旧文件 ID 过期重传及缺失降级。`cli_session_nosave` 断言 PNG 数据 URL 和文档不可用提示。`cli::vision` 验证截断头、PNG、GIF 和 JPEG。 |
| #10 工具与输出 | `cli_tools_whitelist`、`agent_session_mcp`、`session_runtime`、`cli_json_ndjson` 和 `cli::headless` 验证装配、保留名、工具集变化、信号、输出损坏及终态。`m2_acceptance::deepseek_think_streams_and_prediction_only_calibrates_one_request_after_restart` 覆盖工具增量、预测落盘和两个关闭开关。 |
| #12 安装与分发 | `cli_install` 使用 Windows PATH 替身。`cli_scaffold`、`cli_contract` 用产品入口核验帮助、短路、阶段占位、26 个 M2 叶命令帮助与无需前置条件的子命令样例。`cli_skill`、`cli_subcommands`、`cli_checkpoint` 补足有状态用例。按 D3.2 修正子命令规格后仅同步对应的清单摘要。 |
| 七车道、引导与下载 | `cli_providers`、`m2_headless`、`cli::provider`、`cli::setup`、`cli::fetchers` 与 `opencatalog_fetch` 覆盖鉴权、端点、请求头、上限、引导写入、下载门禁和刷新取消。手工在线冒烟 `live_deepseek_smoke` 默认忽略，不计入离线验收。 |
