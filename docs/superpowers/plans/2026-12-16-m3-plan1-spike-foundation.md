# M3 Plan 1（M3.0）：技术 Spike、纯 Rust 依赖锁定与交互底座前置适配执行计划

> **版本**：r3。按 [plan-review.md](../../workflows/plan-review.md) 评审，冻结基线见文末 [Review Status](#review-status)。
> **实现分支**：`feat/m3-plan1-spike-foundation`（开工前从已同步的 `main` 创建）
> **基线提交**：`main` @ `a372cff`（PR #20 已合入 [M3 阶段拆分 r3](../../plans/m3-tui.md)）
> **上游只读参考**：`cb27b90d2979f5f840526100b28ade586d034df9`（`v0.12.0-5-gcb27b90`）。各设备按总纲优先读取 `UPSTREAM-REFERENCE.local.txt`，再查 [UPSTREAM-REFERENCE.txt](../../../UPSTREAM-REFERENCE.txt)；仅作静态源码与 `docs/pitfalls.md` 核对，禁止运行或编译 Go。
> **所属阶段**：[M3 阶段规划](../../plans/m3-tui.md) §M3.0（`S1`–`S4`）
> **前置契约锚点**：[总纲 Global Constraints](../../seek-rust-rewrite-plan.md#global-constraints全局契约所有阶段子文档隐含包含)、[关键技术决策](../../DECISIONS.md)（`D01`–`D20`）、[M2 Schema 规范](../../m2-state-schema.md)、[延后登记](../../deferred.md)

---

## 0. 目标与边界

M3.0 验证技术方案并交付跨层接口。完成后 Plan 2、3 可并行，Plan 4 依赖 1、2，Plan 5 汇合 2、3、4。

1. **依赖审定与纯 Rust / musl 红线扩展（Task 1 / S4a）**：锁定 M3 最小纯 Rust 依赖基线（`ratatui`、`crossterm`、`unicode-width`、`pulldown-cmark`、`insta` 仅作 `dev-dependencies`），建立 `arbitrate-tui` 合法 workspace 依赖边，并在 `tests/dependency_graph.rs` 增加纯层与全 workspace 禁用依赖（`onig_sys`/`x11`/`wayland-sys`/`libz-sys`/`openssl-sys` 等）黑名单校验，确保 Linux `cargo-deny` 与 `x86_64-unknown-linux-musl` 静态链接（无 `PT_INTERP` / 无 `DT_NEEDED`）全绿。
2. **Inline 运行时、终端安全恢复与 Elm 架构骨架（Task 2 / S1 + S3）**：在 `arbitrate-tui` 交付无 alt-screen / 无鼠标捕获的 `Viewport::Inline` + `insert_before` 终端封装、可重入且仅在普通 Rust 线程调用的 `restore_terminal_best_effort()`（覆盖正常退出、幂等 `Once` panic hook 与 `tokio::signal` 线程退出前恢复）、纯函数 `Model/Msg/Effect` 状态机抽象、`tokio::select!` 多源事件合流（隔离阻塞 I/O，验证取消与背压）、`TestBackend` 确定性测试驱动，以及 Plan 2–5 共用的跨层端口 trait（`UpgradeService`、`AgentHandle`、`SubcommandRunner` 与 M4 占位 trait）。
3. **Markdown 与代码高亮选型门禁（Task 3 / S2）**：先定义固定宽度/双主题/宽字符/代码高亮/diff/长 URL/resize 显式布局规格（任意 `width >= 1` 严格满足 `line.width() <= width`，绝不内部放大超宽），默认先实现并验收**方案 A**（`pulldown-cmark` + 零额外依赖纯 Rust 轻量词法高亮器）；仅当方案 A 未通过显式门禁时才引入方案 B（`syntect` `default-fancy` 无 `onig`）并复跑 Task 1 门禁；最终落地 `crates/arbitrate-tui/src/markdown.rs`（含 `unclosed_fence`）并将定案写入 [DECISIONS.md](../../DECISIONS.md) `D21`。
4. **`arbitrate-core::pathop` UNC 卷根 `..` 保护与 `cache::Tracker::reset`（Task 4 / S4b）**：关闭 M0 登记的 `clean_windows` UNC 延后边界，保护 `\\<host>\<share>` 免被 `..` 弹栈，按 M3 r3 实现 Windows PATH Unicode 简单大小写折叠；并在 `arbitrate-core::cache::Tracker` 新增原地清空 `reset(&self)`，确保 `/new` 复位统计时不分裂 `Ledger`/`TrackerCostSink` 共享的 `Arc<Tracker>`。
5. **会话事务与异步预测（Task 5 / S4c）**：保留 M2 公开接口，统一会话身份、检查点与技能视图。`/branch` 复制完整历史，`/compact` 保留父会话并切换到摘要子会话，`/new` 成功后重置共享统计并热重载技能。后台预测只读快照，回流时核对会话与轮次。
6. **子命令与 Flag 解析缓冲输出重构（Task 6 / S4d）**：同时重构 `src/cli/args.rs`（新增 `parse_leaf_to` / `parse_leaf_with_to`）与 `src/cli/subcommands/{skill,memory,hooks,mod}.rs`，使子命令正文输出、帮助文本与 flag 报错全部可注入输出流（跨 await 的 writer 还须 `Send`），彻底杜绝 M3 TUI raw mode 下调用 `/skill`/`/memory`/`/hooks` 向进程 stdout/stderr 泄漏击穿 Inline 界面。

### 明确不做（留待 Plan 2–Plan 5 / M4–M6）

| 能力 | Plan 1 处理边界 | 负责计划 |
| --- | --- | --- |
| `RELEASE-CHANNEL.json`、自升级实现、CLI `-upgrade*`、`clipimage`、`maybe_windows_path_prompt` | Plan 1 仅在 `arbitrate-tui` 定义 `UpgradeService` 端口 trait；实现与 CLI 接入留 Plan 2 | M3 Plan 2 |
| `arbitrate-agent::skilldistill` 与 `drafts show` 相似度差异 | 不触及 | M3 Plan 3 |
| 完整双主题、欢迎横幅、多行输入、`keynorm`、`paste`、`@` 文件补全、建议 placeholder、状态栏 | Plan 1 仅交付 Spike 原型、Markdown 渲染器与 Elm/TestBackend 底座 | M3 Plan 4 |
| 权限/AskUser/`/distill`/`/setup` 模态框、29 个斜杠命令、裸 CLI 切入 `arbitrate_tui::run` | Plan 1 保持 `src/cli/mod.rs` 与 `src/cli/headless.rs` M2 行为不变（含 TUI stub 与 `-upgrade*` stub） | M3 Plan 5 |
| `/goal`、`/agents`、`/worktrees`、cron/subagent 业务实现 | Plan 1 仅固化 `m4_slots` 占位 trait，零 M4 业务逻辑 | M4 |

### 全局红线

- **迁移边界（D01）**：本地锁定提交不可读时停止并要求补齐本地路径或提交。仅用 Rust 实现及验证，禁止引入或运行 Go 源码、工具链、生成脚本和 Go 输出 fixture。产品入口为 `arbitrate`，保留 `SEEK_*`，只使用 Rust 自有配置和数据，不探测、导入、迁移或回退至旧 `~/.seek`、`.seek`。
- **纯层零污染与无 C 链接（D02 / D05）**：`arbitrate-core` 与 `arbitrate-state` 传递闭包严禁引入 `ratatui`/`crossterm`/`unicode-width`/`pulldown-cmark`/`syntect`/`tokio`/`reqwest`/`landlock`；`arbitrate-tui` 严禁依赖 `arbitrate-surfaces`；workspace 严禁开启 `serde_json/preserve_order`；禁止拉入 `onig_sys`/`x11`/`x11-dl`/`wayland-sys`/`libz-sys`/`bzip2-sys`/`zstd-sys`/`openssl-sys` 等破坏 Linux musl 纯静态二进制的 C 依赖。
- **冻结资产原样保留（D18）**：`assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE`、`tests/fixtures/events/*` 逐字节不动。
- **M2 回归保护**：Plan 1 不改变 M2 已签收的 CLI 参数、stdout/stderr、退出码与 既有测试行为。Windows PATH Unicode 比较按 M3 r3 收口。

---

## 1. 模块与文件变更范围

```text
Cargo.toml                                      # Task 1: [workspace.dependencies] 锁定 ratatui/crossterm/unicode-width/pulldown-cmark/insta
Cargo.lock                                      # Task 1: 锁定纯 Rust 依赖树（通过 cargo-deny 与 musl 静态校验）
deny.toml                                       # Task 1: 保持严格许可，仅在确有合规新增许可时经显式审计更新
tests/dependency_graph.rs                       # Task 1: 扩展纯层黑名单与全 workspace C-sys 依赖禁令（含合成反例）
docs/DECISIONS.md                               # Task 3: 定案后追加 D21（Markdown/高亮渲染选型与规格门禁）
.github/workflows/ci.yml                        # Task 2/3: 在 Linux 额外链接并检查实际使用 TUI 的 musl Spike
docs/plans/m3-tui.md                            # 仅在最终跨层接口与 §3 有差异时，同一实施 PR 同步签名
docs/m2-state-schema.md §2.5                    # Task 5: 实施同一 PR 记录首次完整保存入口，不改变 M2 create 语义和磁盘格式

crates/arbitrate-core/
  src/pathop.rs                                 # Task 4: clean_windows UNC \\<host>\<share> 卷根保护、Unicode 简单折叠及统一 PATH 比较
  src/cache.rs                                  # Task 4: Tracker::reset(&self) 原地复位统计（不分裂共享 Arc<Tracker>）
  tests/pathop.rs                               # Task 4: UNC 边界与 Windows PATH 比较回归用例
  tests/cache.rs                                # Task 4: Tracker::reset 清除 turns/base/extra/children 且保留共享引用测试
  Cargo.toml                                    # Task 1/4: 如需纯 Rust Unicode 简单折叠库，仅引入算法依赖
src/cli/install.rs + tests/cli_install.rs        # Task 4: 注入后端与生产共用 PATH 判断，验证无重复写入

crates/arbitrate-state/
  src/session/store.rs + tests/session.rs       # Task 5: 托管子会话的首次完整保存和故障验证

crates/arbitrate-tools/
  src/tools/skill.rs                            # Task 5: Skill 支持动态 Arc<RwLock<Arc<SkillSet>>> 读取（向后兼容既有 Arc<SkillSet>）
  src/tools/plan/artifact.rs                    # Task 5: plan::artifact::Writer 支持动态 session_id 读取源（向后兼容静态 ID）
  src/tools/bash.rs                             # Task 5: Bash 内部 支持共享检查点槽位读取
  src/tools/write.rs                            # Task 5: WriteFile 支持共享检查点槽位读取
  src/tools/edit.rs                             # Task 5: EditFile 支持共享检查点槽位读取
  src/tools/snapshotter.rs                      # Task 5: 动态检查点槽读取辅助（保留既有 Option<Arc<CheckpointManager>> 接口语义）
  src/tools/session.rs                          # Task 5: 新增带动态槽的装配入口，旧入口和 BuiltinDependencies 不变
  src/tools/mod.rs                              # Task 5: 从私有 session 模块重导出新入口与所需槽类型

crates/arbitrate-agent/
  src/agent.rs                                  # Task 5: Agent::set_system_prompt(&mut self, prompt)（空闲校验 + 更新系统消息）
  src/plan_bridge.rs                            # Task 5: 重置会话级步骤、批次与临时授权，保留用户模式
  src/memory_hook.rs                            # Task 5: 复用现有 session_start 清空快照，仅核对
  src/hooks/shell.rs                            # Task 5: ShellRunner 同步环境与审计 ID，保留 ShellContext 结构
  src/session.rs                                # Task 5: SessionRuntime 交互生命周期方法（compact_session/fork_session/reset_for_new/record_prediction/访问器）
  tests/session_runtime.rs                      # Task 5: 交互单写者锁、Tracker::seal/reset、失败回滚、动态 session_id/skill/checkpoint 与无锁预测测试

crates/arbitrate-tui/
  Cargo.toml                                    # Task 1: 绑定 workspace 依赖（严禁依赖 arbitrate-surfaces）
  examples/inline_spike.rs                      # Task 2/3: 可运行的 Rust 原型，独立验证 Inline、退出与渲染依赖
  src/
    lib.rs                                      # Task 2/3: 导出 terminal/elm/loop_driver/markdown/ports/test_driver
    terminal.rs                                 # Task 2: Inline 终端封装、insert_before、restore_terminal_best_effort、Once panic hook
    elm.rs                                      # Task 2: Model/Msg/Effect 核心 trait 与纯同步更新契约
    loop_driver.rs                              # Task 2: tokio::select! 多源事件循环、阻塞读线程、背压与取消
    ports.rs                                    # Task 2: UpgradeService / AgentHandle / SubcommandRunner / M4 占位 trait 与 TuiOptions 骨架
    markdown.rs                                 # Task 3: 定案纯 Rust Markdown/代码块/diff 渲染器与 unclosed_fence
    test_driver.rs                              # Task 2: TestBackend 确定性状态机与单元格断言测试工具
  tests/
    inline_loop.rs                              # Task 2: 事件合流、取消、背压、动态高度、超限分块与终端恢复测试
    markdown_spike.rs                           # Task 3: 40/80/120 宽、dark/light、宽字符/代码/diff/resize 规格断言 + 人工审查 insta 快照
    contracts.rs                                # Task 2: 跨层端口 trait（UpgradeService/M4 占位/AgentHandle/SubcommandRunner）编译与行为自测

src/cli/
  args.rs                                       # Task 6: 新增 parse_leaf_to / parse_leaf_with_to（原 parse_leaf* 薄包装透传 stderr）
  subcommands/
    mod.rs                                      # Task 6: 暴露可注入 stdout/stderr 的缓冲分发入口 run_captured
    memory.rs                                   # Task 6: run_with_io(args, out, err) + parse_leaf_to
    hooks.rs                                    # Task 6: run_with_io(args, out, err) + parse_leaf_to
    skill.rs                                    # Task 6: run_with_io(args, out, err) + 私有解析、usage 与 JSON writer
tests/
  cli_subcommands_buffered.rs                   # Task 6: 验证 skill/memory/hooks 正常、--help 与非法 flag 均完整捕获且零泄漏至真 stdout/stderr
```

---

## 2. 分任务实施规格（Task 1 – Task 6）

### Task 1（S4a）：锁定 M3 纯 Rust 依赖并扩展依赖图门禁

**目标**：一次性锁定 M3 最小纯 Rust 依赖基线并守住分层与 Linux musl 纯静态二进制红线，消除与 Task 3 的依赖循环。

**详细要求**：
1. 在根 `Cargo.toml` `[workspace.dependencies]` 锁定以下最小依赖基线（均须兼容固定 Rust `1.90.0` + edition 2024 并锁定入 `Cargo.lock`）：
   - `ratatui`（`default-features = false, features = ["crossterm"]`）
   - `crossterm`（禁用 `event-stream` 可选依赖——由专用阻塞读线程向 `tokio::sync::mpsc` 推送事件，避免额外 async-stream 传递依赖且 Windows Console API 更稳）
   - `unicode-width`（与 `ratatui` 对齐主版本，避免 `cargo-deny` `multiple-versions` 告警）
   - `pulldown-cmark`（`default-features = false`，纯 Rust 解析）
   - `insta`（仅作为 `crates/arbitrate-tui` 的 `[dev-dependencies]`，不进入任何生产二进制依赖树）
   - 字素切分与 Windows PATH 简单大小写折叠分别选用兼容工具链的纯 Rust 实现。字素分割仅由 TUI 使用，简单折叠按默认非 Turkic 的单码点映射处理。新增依赖先核许可、构建脚本及传递依赖，不依赖 Go 生成数据。
   - 注：Task 3 默认采用方案 A（`pulldown-cmark` + 零额外外部依赖纯 Rust 轻量词法高亮器）；仅当方案 A 未过显式规格门禁时，才由 Task 3 评估追加 `syntect`（`default-features = false, features = ["default-fancy"]`）并复跑本任务全部门禁。
2. `crates/arbitrate-tui/Cargo.toml` 引入 `arbitrate-core`、`arbitrate-state`、`arbitrate-tools`、`arbitrate-deepseek`、`arbitrate-llm`、`arbitrate-agent`、`tokio`、`serde`、`serde_json`、`ratatui`、`crossterm`、`unicode-width`、`pulldown-cmark`，**严禁**引入 `arbitrate-surfaces`。
3. 扩展 `tests/dependency_graph.rs`：
   - 将 `pulldown-cmark`、`unicode-width`、`syntect` 加入 `FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS`（验证 `arbitrate-core` 与 `arbitrate-state` 仍零 UI/渲染依赖）；
   - 新增全 workspace 静态二进制 C-sys 黑名单测试：检验 `cargo metadata --locked`（默认与 `--all-features`）的全部 `resolve.nodes` 不含 `onig_sys`、`libz-sys`、`bzip2-sys`、`zstd-sys`、`openssl-sys`、`x11`、`x11-dl`、`wayland-sys`，并配套合成反例单测验证检出能力。
4. 使用定向 Cargo 依赖解析更新锁文件，核对无关包未漂移。随后所有构建、测试和 Clippy 使用 `--locked`。Task 1 先验依赖图与现有产品门禁，Task 2 加入可运行原型，Task 3 用最终高亮器复验实际链接产物（§3）。

**验收命令**：
- `cargo test --workspace --all-features --locked --test dependency_graph -- -q`
- `cargo check --workspace --locked`
- `cargo clippy --workspace --locked -- -D warnings`

---

### Task 2（S1 + S3）：`arbitrate-tui` Inline 终端运行时、安全恢复、Elm 骨架与跨层端口

**目标**：打通无 alt-screen / 无鼠标捕获的 Inline 渲染与异步事件合流原型，固化纯函数 Elm 约定、跨层 trait 端口与 `TestBackend` 测试框架。

**详细接口与行为契约**：
1. **`terminal.rs`（Inline 模式与终端安全恢复）**：
   - 启用 raw mode 后立即建立作用域守卫，后续初始化失败同样恢复。`restore_terminal_best_effort()` 幂等且不 panic，依次关闭 bracketed paste、显示光标、退出 raw mode 并 flush，任一步失败仍尝试后续步骤。区分未启用、恢复中与已完成，二次信号不得把其他线程正在恢复误判为已经恢复。
   - **线程/信号安全边界**：`restore_terminal_best_effort()` 仅允许在普通 Rust 线程调用（正常退出、`Drop`、panic hook、`tokio::signal` 任务线程），**严禁注册进原始 POSIX `sigaction` C 信号回调**；
   - `install_panic_hook()` 使用 `std::sync::Once` 幂等安装（链式调用先前 hook 前先执行 `restore_terminal_best_effort()`），避免测试多次调用导致 panic hook 无限嵌套；
   - `InlineTerminal<B: Backend>` 使用 `TerminalOptions { viewport: Viewport::Inline(initial_height) }`，**严禁**调用 `EnterAlternateScreen` 或 `EnableMouseCapture`；
   - `commit_scrollback(&mut self, lines: &[ratatui::text::Line<'_>]) -> io::Result<()>`：经 `Terminal::insert_before(height, |buf| ...)` 将已提交内容刷入终端原生 scrollback；
   - `desired_height` 驱动实际 Inline 视口增减，收缩清除残留行，resize 不重复提交历史。尺寸有效时不超过终端高度，不用空行垫底，尺寸为零暂停绘制。按渲染行计阈值，未闭合围栏延迟到闭合或两倍阈值，期间限高显示尾部。到硬上限按完整渲染行提交，保留围栏上下文续绘。原始消息完整保留，最终提交不重复、不丢行。Task 2 用可控围栏状态做原型，Task 3 接入 `unclosed_fence`。
   - `examples/inline_spike.rs` 在 TTY 演示输入、动态高度、流式分块与退出。普通 Rust 任务接收平台支持的外部信号（Unix SIGINT/SIGTERM，Windows 控制台事件），首次有序关闭，再次触发须先恢复终端再强退。强退不能依赖 `Drop` 或等待被阻塞的事件循环。保留 M2 CLI 信号行为，产品接线归 Plan 5。
2. **`elm.rs`（纯函数 Elm 映射约定）**：
   - 定义 `pub trait AppModel`:
     - `type Msg: Send + 'static;`
     - `type Effect: Send + 'static;`
     - `fn update(&mut self, msg: Self::Msg) -> Vec<Self::Effect>;`（纯同步、无 `.await`、无真实 I/O）
     - `fn desired_height(&self, width: u16, max_height: u16) -> u16;`
     - `fn render(&self, frame: &mut ratatui::Frame<'_>);`
   - 定义基础 `CoreMsg` / `CoreEffect` 原语（终端按键/粘贴/resize、Agent 事件、流结束、审批/AskUser 请求、1min 状态栏 tick、150ms 横幅 tick、后台通知、M4 唤醒替身、外部信号取消、提交 scrollback、退出）。
3. **`loop_driver.rs`（`tokio::select!` 多源事件合流）**：
   - 终端输入由专用 OS 线程（`std::thread::spawn`）执行 `crossterm::event::poll` / `read`，经有界 `tokio::sync::mpsc::channel`（容量 128）投递至主循环，使用有限轮询超时，退出先置停止标志并关闭接收端，唤醒满队列中阻塞的投递，再在阻塞线程 join，绝不阻塞 async worker 线程；
   - 主循环使用 `tokio::select!` 合流：终端输入、Agent 事件流、审批/AskUser 通道、状态栏/横幅定时器、外部 `CancelSignal`、后台通知与 M4 替身通道；
   - 用现有 `ApprovalCallback`、`SingleAskCallback`、`AskUserCallback` 适配审批、单问和批量提问。由适配器持有当前轮的取消信号，保留回调签名。请求入队和等待回复均监听取消或断连，取消时拒绝审批、单问返回取消、批量保留已答并将余项标为取消。流式中 Esc/Ctrl+C 取消当前轮，继续收取终态并等待 `wait_idle()` 后恢复可输入状态。整体关闭时才停止读线程，取消活跃流并排空或断开通道，禁用已关闭的 select 分支，避免忙循环。
   - 由异步执行器运行 Effect，结果以 Msg 回送。阻塞 I/O（磁盘/子进程/文件树扫描 effect）统一通过 `tokio::task::spawn_blocking` 执行，不堵塞事件循环渲染帧。
4. **`ports.rs`（Plan 2–5 共享跨层端口）**：
   - `BoxFuture<'a, T>` 在本地定义为 `Pin<Box<dyn Future<Output = T> + Send + 'a>>`。`TuiOptions` 汇集端口及可选槽位。测试用内存替身，生产适配保留给 Plan 2–5。
   - `pub trait UpgradeService: Send + Sync`：`channel_configured(&self) -> bool`、`is_dev_build(&self) -> bool`、`check(&self, cancel: CancelSignal) -> BoxFuture<'_, Result<Option<ReleaseInfo>, UpgradeError>>`、`run(&self, opts: UpgradeRunOpts, cancel: CancelSignal) -> BoxFuture<'_, Result<UpgradeOutcome, UpgradeError>>`、`load_check_cache(&self) -> Option<CheckCacheEntry>`、`save_check_cache(&self, entry: &CheckCacheEntry) -> Result<(), String>`；
   - `pub trait AgentHandle: Send + Sync`：消费侧最小抽象（`prompt`、`prompt_files`、`messages`、`reset`、`summarise`、`set_model`、`set_effort`、`set_mode_label`、`attach_predicted_next`、`record_prediction`、`cancel` 和 `wait_idle`，预测按 Task 5 经单一入口校验和提交）；
   - `pub trait SubcommandRunner: Send + Sync`：`run_captured<'a>(&'a self, verb: &'a str, args: &'a [String]) -> BoxFuture<'a, CapturedOutput>`（`CapturedOutput { stdout: String, stderr: String, error: Option<String> }`）；
   - M4 占位 trait：`GoalPanelProvider`、`SubagentPanelProvider`、`WorktreePanelProvider`、`CronBadgeProvider`、`SessionNotifier`，均在 `M4Slots` 结构体中以 `Option<Arc<dyn ...>>` 持有（默认全部 `None`）。
5. **`test_driver.rs`（Rust `TestBackend` 测试驱动）**：
   - 提供 `TestHarness<M: AppModel>`，封装 `Terminal<TestBackend>`、`send(msg)`、`drain_effects(...)`、`render_to_string()`、`assert_no_line_overflow()`（基于 `unicode-width` 断言每行显示列宽严格 `<= width`）与 `committed_scrollback()` 断言接口。

**验收用例（`crates/arbitrate-tui/tests/inline_loop.rs` & `contracts.rs`）**：
- `inline_dynamic_height_grow_and_shrink_leaves_no_artifacts`：在 `TestBackend(80, 24)` 上模拟展开菜单→关闭模态框，验证每行无残影且不超终端高度。
- `oversized_live_stream_commits_chunks_within_terminal_height`：流式内容超过终端高度时，断言触发 `commit_scrollback` 且实时区始终 `<= term_height`。
  另测普通文本、围栏闭合后提交和两倍阈值强制分段，校验顺序、全文与跨帧去重。
- `select_loop_cancels_in_flight_approval_without_deadlock`：覆盖审批、单问和批量的入队阻塞、等待回复与掉线，校验拒绝或取消内容。区分取消后下一轮仍可输入与整体关闭，满输入队列下关闭在 1s 超时保护内回收读线程。
- `select_loop_backpressure_and_m4_wake_stub`：高频 Agent 事件 + 定时 tick + M4 替身唤醒通道合流无丢失关键终态事件。
- `restore_terminal_best_effort_and_panic_hook_are_idempotent`：用可记录的终端操作、信号源和退出替身验证正常退出、初始化半途失败、panic、首个及第二个信号的调用顺序与重复安装。强退记录必须晚于恢复，panic hook 在隔离的 Rust 子进程验证，测试不修改宿主终端。
- `ports_m4_slots_default_none_and_traits_are_object_safe`：以 `dyn` 替身走通请求与响应，验证空槽。用最小 App 驱动 `update → Effect → Msg → render`，断言事件顺序、单元格与实际提交到后端的滚动内容。

---

### Task 3（S2）：Markdown 与代码高亮选型门禁及渲染器落地

**目标**：完成 M3 最高风险项（替代上游 `glamour`），先定显式规格再验收落地，并固化决策 `D21`。

**详细要求**：
1. **显式布局与可读性规格（测试先行，不以当前输出自证）**：
   - 测试矩阵为 `0`、`1`、`12`、`40`、`80`、`120` 列 × `dark` / `light`。0 列返回空 `Vec`。按完整字素簇折行，单簇宽于整行时显示单格 `?` 并保留原文，放宽后恢复。缩进、列表和引用前缀须给正文留空间。
   - **严格宽度红线**：对任意 `width >= 1`，输出的每一行必须满足 `line.width() <= width as usize`（绝不在渲染器内部把小宽度放大到 20 列导致 Inline 软换行鬼影；仅当调用方无已知终端尺寸时由调用方回退传入 `80`）；
   - 必测以下九类样例。全部采用自有合成文本，`go` 仅作为语言标签测试高亮，不引入 Go 源文件、编译器或运行时。
     1. H1–H3 标题层级（带视觉层级区分，无裸 `#` 残留）；
     2. 嵌套有序/无序列表（缩进对齐、换行悬挂对齐）；
     3. 引用块 `>`（左侧竖线前缀 + muted 样式）；
     4. 围栏代码块（`rust`/`go`/`json`/`bash` 语法着色，超宽行按宽度安全折行不溢出）；
     5. `diff` 代码块（`+` 绿、`-` 红、`@@` 淡色，对齐上游 `colorizeDiffBlocks`）；
     6. 超长无空格 URL（按终端宽度硬折行，不撑爆单元格）；
     7. 中文全角、中英混排、标点与组合字符、emoji（含 ZWJ 序列）（每行 `unicode_width <= width`，严禁在多字节 UTF-8 或双宽字符中间劈裂）；
     8. 嵌套反引号围栏（```` ``` ```` 内嵌 ```` `` ````）与窗口宽度 `120 → 40 → 80` 连续 resize（纯函数重算，无陈旧行宽缓存）。
     9. 表格保留列名和数据，过窄时按行展开为有序的列名和值，逐列折行。
2. **默认方案 A + 备选方案 B 门禁规则**：
   - **默认实现方案 A**：`pulldown-cmark`（纯 Rust AST/事件流）+ 自研纯 Rust 轻量词法高亮器（支持 `rust`/`go`/`json`/`bash`/`toml`/`python`/`js`/`ts`/`diff` 关键字、字符串、注释、数字与 diff 着色，零新增外部 crate、零 `onig_sys`）；
   - **备选方案 B**：仅当方案 A 在上述九类样例中无法满足可读性门禁时，才引入 `syntect`（`default-features = false, features = ["default-fancy"]`）并复跑 Task 1 全部 `dependency_graph` + `cargo-deny` + Linux musl `readelf` 门禁；
   - **稳定对外接口（`crates/arbitrate-tui/src/markdown.rs`）**：
     - `pub enum ThemeKind { Dark, Light }`
     - `pub fn render_markdown(input: &str, width: u16, theme: ThemeKind) -> Vec<ratatui::text::Line<'static>>`
     - `pub fn unclosed_fence(input: &str) -> bool`（精准识别行首 ≤3 空格缩进的 ` ``` ` 与 `~~~` 围栏开闭与长度匹配，供 Plan 4 安全分块提交复用）
   - 同一实施 PR 写入 [DECISIONS.md](../../DECISIONS.md) `D21`。记录依赖版本及特性、宽度规格、可读性审查、同一目标和 profile 下的编译耗时、产物体积与 musl 证据。B 未触发时写明原因，禁止虚构测量值。

**验收用例（`crates/arbitrate-tui/tests/markdown_spike.rs`）**：
- `markdown_matrix_respects_width_and_content`：九类样例覆盖上述矩阵。分别断言布局、层级、缩进、表格顺序、主题样式和每行列宽。0 列与单簇超宽按约定降级，其余情形正文完整。用 `TestBackend` 检查实际单元格、颜色及宽字符占位，resize 后与相同尺寸全新绘制对照，确保没有残留。
- `diff_block_applies_add_and_remove_styles`：验证 `+` 行应用添加色、`-` 行应用错误色。
  对方案声明支持的每种语言使用最小合成标记，核对关键字、字符串、注释、数字中适用项的样式以及未知语言的纯文本降级。
- `cjk_and_long_url_wrap_cleanly_on_resize`：验证 `120 → 40 → 80` 重渲染精确收敛。
- `unclosed_fence_handles_backticks_tildes_and_nested_lengths`：覆盖未闭合围栏、四反引号包三反引号、行内反引号不误判。
- 人工审查的 `insta` 快照测试（覆盖 80 列 dark 主题典型复合文档与 40 列窄屏折行），首次生成后逐行人工审阅视觉可读性再提交快照文件。

---

### Task 4（S4b）：`arbitrate-core::pathop` UNC 卷根 `..` 保护与 `cache::Tracker::reset`

**目标**：关闭 M0 延后至 M3 的 `pathop::clean_windows` UNC 边界，并在 `arbitrate-core::cache::Tracker` 增加原地复位接口以服务 `/new` 共享计数归零。

**详细要求**：
1. **`crates/arbitrate-core/src/pathop.rs`**：
   - 修改 `clean_windows(path: &str) -> String`：
     - 保持盘符路径（`C:\a\..\b` → `C:\b`、`C:` → `C:.`）与相对路径既有行为 100% 不变；
     - 当识别为 UNC 路径（`vol_end == 0 && p.starts_with("\\\\")`）时，解析紧随 `\\` 后的前两段（`<host>` 与 `<share>`）；若两段均存在且非空、非 `.`、非 `..`，则将 `\\<host>\<share>` 锁定为不可弹栈的卷根，后续段按 rooted 规则清理（多余 `..` 在卷根处丢弃，绝不弹出 `<share>` 或 `<host>`）；
     - 畸形 UNC（如 `\\`、`\\host`、`\\host\..\x`）保持不 panic、不越界切片的确定性清理行为。
   - 统一 `path_contains_dir(..., true)`、Windows 进程 PATH、用户 PATH（含 `$VAR` 展开）及 `src/cli/install.rs::run_install_with` 的比较逻辑。双方先按对应平台清理，再按 `strings.EqualFold` 的 Unicode 简单折叠比较，禁止仅处理 ASCII、全量大小写扩展或额外规范化。非 Windows 生产路径仍区分大小写。
2. **`crates/arbitrate-core/src/cache.rs`**：
   - 为 `Tracker` 新增 `pub fn reset(&self)`：在 `self.inner` 锁内清空 `turns`、`base_usage`、`base_cost = 0.0`、`extra_cost = 0.0`、`children` 与 `has_base = false`（不修改 `has_parent` 收养标记）；
   - 使 `/new` 原地归零时，所有已持同一 `Arc<Tracker>` 的 `Ledger`、`TrackerCostSink`（`fileroute`/`web_search`）与 TUI 状态栏同步归零，绝不发生引用分裂。

**验收用例（`crates/arbitrate-core/tests/pathop.rs` & `tests/cache.rs`）**：
- `clean_windows_protects_unc_host_and_share_from_dotdot`：覆盖 `\\server\share\a\..\b` → `\\server\share\b`、`\\server\share\..\..\etc` → `\\server\share\etc`、`//server/share/dir/../../..` → `\\server\share`、`\\server\share` → `\\server\share` 及畸形 UNC 不 panic。
- `windows_path_uses_unicode_simple_fold`：`Ä/ä`、`Σ/ς`、`K/k` 等价，`ß/ss` 与组合、分解形式不等价。经注入的 `WindowsBackend` 覆盖用户、进程与变量展开路径，断言安装判断一致且不重复追加，不触碰真实 PATH 或注册表。
- `tracker_reset_clears_totals_and_last_across_shared_arc_clones`：验证 `set_base_locked` 后追加 `record`、`record_flat_cost` 与新收养的子 Tracker 后调用 `reset()`，所有 `Arc<Tracker>` 克隆观察到 `cumulative() == Usage::default()`、`cumulative_cost() == 0.0`、`last() == Usage::default()`，且后续新 `record` 正常累计。

---

### Task 5（S4c）：`arbitrate-agent::SessionRuntime` 交互单写者锁、动态槽位与无锁预测扩展

**目标**：完整打通 TUI 交互命令（`/compact`、`/branch`、`/clear`/`/new`）与无锁后台建议回复的底层会话运行时事务，严守上游 `cb27b90d` 语义、`D08` 单写者锁不变量与 `Tracker::seal()` / `reset()` 契约。

**共享状态与接口（保留 M2 公开签名）**

1. 在 `tools/session.rs` 增加接收动态槽的装配入口，旧入口按静态配置委派。保持 `BuiltinDependencies`、`BashOptions`、`ShellContext` 等公开结构体字面量可用，不能靠新增必填的 `Option` 字段兼容。沿用 `Skill::new`、`Skill::with_stats` 等已有构造器。
2. 用同一活动会话快照提供 ID、检查点与技能表。运行时在空闲切换点更新 `self.id`、`AgentConfig.session_id`、`plan::artifact::Writer` 和统计回调。在 SessionBuilder 装配时包装既有 `skill_stats` 的 `EnvFn`，覆盖启动时捕获的静态 ID 与模型。ShellRunner 的 `SEEK_SESSION_ID`、审计行取同一次 ID 快照。Agent pre-turn、bash/write/edit、访问器及 shutdown 均读取当前检查点。动态槽已接入但值为 `None` 时禁止回退旧实例。调用工具前复制快照，锁不跨 I/O 或 await。
3. `Agent::set_system_prompt(&mut self, prompt: String)` 仅在空闲时更新系统提示，重建首条系统消息并保持提交边界一致。`PlanBridge::reset` 先在锁内清除批次和待发事件，释放锁后再调用会回调 sink 的 `plan.clear()`，不产生旧事件。重置本会话临时批准，保留用户的权限偏好和当前工作流，避免将计划模式无条件改为普通模式。
4. 暴露 `policy()`、`memory_project()`、`checkpoint()`、`is_saving()` 与当前技能表的只读访问。保留 `SessionBuilder` 的审批、单问、批量回调和 `MemoryHookOptions::observe_results`，用 agent 侧本地替身验证回调可到达，禁止反向依赖 TUI，不提前实现模态框。

**会话切换与回写的共同约束**

- `SessionRuntime` 串行处理会话切换、预测回写和发起新轮次。活跃流中拒绝切换。收到终态后仍要消费事件至通道关闭并等待 `wait_idle()`，同时检查提交失败状态。失败的 ledger 须经 M2 恢复流程重开，禁止用重置标志掩盖失败。阻塞存储、检查点清理与技能加载用专用工作线程或 `spawn_blocking`，UI 可继续处理输入和取消。
- 持久化模式由现有 writer 判定。检查目标 ID、存储目录与检查点归属，拒绝模式或 ID 不一致的组合。先确认父会话完整历史已提交，必要时由原 writer 保存待同步的元数据。父保存失败则停止。分支与压缩均不可将新消息写回父历史。
- `Store::create` 只发布计数为零的首行，随后 `save_atomic_at` 失败会留下可被 `latest` 选中的空子会话。为预填充子会话增加专用的 `Store::create_committed_at`，复用 D08 的 ID 校验、稳定锁、锁内判重和绑定的 `SessionWriter`，通过 `save_atomic_at` 一次发布完整首行和全部消息。失败时不得发布空首行或删除已有会话及稳定锁文件。保留原 `create` 和 `Storage::Create` 行为，不使用独立 transcript 写入口。实施 PR 同步 [M2 Schema §2.5](../../m2-state-schema.md) 的入口说明，保留 D08 单写者及同目录原子替换语义。
- 成功发布前保留原 writer、历史、ID、技能、检查点和共享统计。可失败的准备在切换前完成。发布后完成不可中断的状态交接，更新 writer、活动 ID、工具与检查点，重置 ledger 轮次与调用数。对卸下的旧检查点执行一次 `on_session_end()`，遵守 `keep_on_exit`，再释放旧锁。收尾诊断不把已发布的切换报告为可重试失败。关闭时等待在途事务结束。

**交互事务方法**

1. **后台预测**。从 `Agent::predict_next` 提取可复用的资格检查和快照准备，保留原 API、DeepSeek 车道、开关、成功轮次一次性标志、末条助手消息无工具调用和 `should_predict` 条件。`history_snapshot` 返回自有历史和包含会话 ID、轮次版本的令牌。后台仅持快照、`Predictor` 和取消信号调用 `suggest`，不得独占 Agent。新输入、新轮次或切换会话使旧令牌失效。
   - `record_prediction` 在实际提交前复核令牌、空闲态、末条消息和取消状态，丢弃空结果及过期结果。写入线程通过 `Ledger::prediction` 保存，成功才由运行时调用 `attach_predicted_next`，失败恢复原值。内存模式仅更新当前消息。不得重复调用会自动保存的 `predict_next`。
2. **`compact_session`**。通过 `Agent::summarise` 取得摘要与用量，绑定发起时的会话与历史版本。失败、取消或版本过期不替换历史。成功后构造以下两条引导消息。
   1. `user`：`"Here is a summary of our earlier conversation. Continue from this context:\n\n" + summary`
   2. `assistant`：`"Understood — I have the context. Ready to continue."`
   - 持久模式下分配新 ID，以原 ID 为 `parent_id`，子会话只保存上述消息对，系统提示单独存放。轮数、工具调用数归零。保留当前模型、effort、cwd、工具清单、plan/yolo 及原累计用量与锁定费用。摘要用量按本次模型和同一计价时段预计算，子会话成功发布后才对共享 Tracker 调一次 `record` 和 `seal`，更新 Agent 历史并完成交接。
   - `--no-save` 仅更新内存历史并同样记账、封存，不分叉、不切 ID。返回 `CompactOutcome { snapshot_id: Option<String>, active_id: String }`，内存模式无快照 ID。
3. **`fork_session`**。无 writer 时明确返回 `/branch` 不可用，ID、历史、计数和磁盘均不变。持久模式基于原 writer 的完整已提交历史调用 `Session::fork`。该方法会清空 effort、工具、用量及费用，首存前应从活动配置和 Tracker 补齐，保留当前模型和模式，轮数与工具调用数从零开始。子会话发布后继续使用原对话历史，不清空共享 Tracker。
4. **`reset_for_new`（`/clear` 与 `/new`）**。先准备无父链接的新会话、技能表、检查点和提示。沿用启动时的 `project_section`、cwd、日期与 MCP 段，不重读 `AGENTS.md`。技能加载失败时沿用原技能表并给出诊断。技能清单与 Skill 工具消费同一份表。以同一目标模式生成 prompt、策略与持久化 plan/yolo，清除旧计划步骤、批次及临时批准。
   - 持久模式先通过 `Store::create` 成功取得新空会话 writer，内存模式只生成新 ID。重建或创建失败仍可继续原会话，不发旧 SessionEnd、不清理旧检查点。成功后用旧身份和统计触发一次 SessionEnd，完成交接，清零 ledger 计数并原地 `tracker.reset()`、更新系统提示并 `agent.reset(vec![])`。新 ID 生效后仅发一次 SessionStart，复用 `MemoryHook::session_start` 的观察队列收尾和首轮快照复位，不再增加重复的重置入口。

**验收用例（`crates/arbitrate-agent/tests/session_runtime.rs` 与 `crates/arbitrate-state/tests/session.rs`，内部写入故障注入放 `store.rs` 单元测试）**：
- `compact_session_preserves_snapshot_forks_child_and_seals_tracker`：父历史仍可恢复，子会话首读和重启恢复均仅含摘要消息对及单独的系统上下文，核对父子 ID、轮数、用量、费用与清零的 last。覆盖过期摘要、取消、保存失败、内存模式与跨计价时段。
- `fork_session_publishes_child_before_releasing_parent_lock_and_updates_shared_slots`：复制完整历史并可续写，首轮前重启核对 effort、工具及锁定成本。验证 shell 环境与审计、计划快照、技能统计、pre-turn、工具和退出均使用新身份或新检查点，覆盖旧检查点保留与清理。无盘模式明确拒绝分支。
- 在 state 层验证锁冲突、已存在 ID、首次完整发布前注入写失败，断言旧文件未受损、无空子会话、`list/latest` 不误选、稳定锁仍存在。运行时对三种切换分别验证失败后旧锁仍持有且原会话能继续提交，成功后新锁独占、旧锁可重新获取。独立覆盖 ledger 已失败时拒绝继续写入。
- `reset_for_new_preserves_session_on_failure_and_reloads_skills`：验证旧 End → 新 Start 顺序、技能热重载与失败回退、项目段不变、记忆重新注入、共享统计清零及计划模式一致。验证 `/new`、`/compact`、拒绝 `/branch` 和预测在 D10 三目录不存在或已有数据两种基线下均不写盘。
- `record_prediction_rejects_stale_results`：覆盖禁用与非 DeepSeek、正常提交、活跃流拒绝、取消、写入失败回滚及新输入、下一轮已结束或已切换会话时迟到的预测。断言过期结果不改内存或文件，后台等待不阻塞新输入。
- 用 M2 的完整结构体字面量验证旧装配入口仍可编译，动态入口验证三类回调、记忆与检查点访问，检查点切换到 `None` 后不得再触发旧管理器。

---

### Task 6（S4d）：`src/cli/args.rs` 与 `src/cli/subcommands/{skill,memory,hooks}.rs` 可注入缓冲输出重构

**目标**：彻底消除 `skill`/`memory`/`hooks` 子命令（含 flag 解析帮助与报错）对进程 raw stdout/stderr 的硬编码输出，保证 TUI Inline 模式安全捕获。

**详细要求**：
1. **`src/cli/args.rs`**：
   - 新增 `pub(super) fn parse_leaf_to(args: &[String], specs: &[(&str, FlagKind)], usage: &str, stderr: &mut dyn Write) -> Result<FlagParser, String>` 与 `pub(super) fn parse_leaf_with_to(..., stderr: &mut dyn Write, validate_string: ...) -> Result<FlagParser, String>`，将 `FlagError::Invalid` 错误信息与 `usage` 写入 `stderr` writer；
   - 既有 `parse_leaf` / `parse_leaf_with` 保留签名不变，薄包装为调用 `*_to(..., &mut io::stderr())`。
2. **`src/cli/subcommands/{memory,hooks,skill}.rs`**：
   - 在子命令模块新增 `run_with_io(args, stdout, stderr) -> Result<(), String>`。同步入口接收 `&mut dyn Write`，异步 hooks 及跨 await 的辅助函数接收 `&mut (dyn Write + Send)`。保留现有 `run` 的签名和可见性，在 CLI 边界透传进程标准流。
   - 包括辅助函数在内，所有输出都写入注入的 writer。覆盖 `skill::write_json` 直接锁 stdout 的路径，pretty JSON 和末尾换行必须写入同一缓冲区。保留表格、hooks 加载诊断、`ux_error` 和 I/O 错误传播。
   - `memory`、`hooks` 按需使用 `parse_leaf_to` 或 `parse_leaf_with_to`，保留自定义校验。技能私有 `parse`、`usage_error` 也注入 stderr，注意其 usage 自带的打印换行与共享解析器直接输出 usage 的差异。
3. **`src/cli/subcommands/mod.rs`**：
   - 新增 `pub async fn run_captured(verb: &str, args: &[String]) -> (String, String, Option<String>)`，仅路由 `skill`、`memory`、`hooks`。同步阻塞工作（含下载、文件操作）用自有参数与缓冲区放入 `spawn_blocking` 或专用线程。保留 hooks 异步加载，隔离同步分支。任务失败转为返回错误。捕获路径不调用 `cli::fail`，错误单独传回，避免重复打印。Plan 5 映射为 `CapturedOutput`，裸 `/hooks` 默认 `list` 由 TUI 调用方处理，原 CLI 无参帮助保持不变。
4. **行为零变化守卫**：不改动任何参数解析逻辑、文案、退出码或 UX 错误语义。

**验收用例（`tests/cli_subcommands_buffered.rs`）**：
- `memory_hooks_and_skill_capture_normal_help_and_invalid_flag_output`：三命令分别覆盖正常、无参、顶层与叶级 `--help`、非法 flag 和业务报错，另测 `skill list --json`。逐项断言 stdout、stderr 和返回错误，包括 usage、末尾换行、仅写诊断但返回成功的分支。按 [CLI 契约](../../cli-source-audit.md) 保留原 CLI 退出码与错误前缀，复跑 `tests/{cli_skill,cli_subcommands,cli_contract}.rs`。
- 对真实 `run_captured` future 作 `Send` 编译断言。在隔离的 Rust 测试子进程中禁用测试框架的输出捕获，通过临时文件传回结果，排除固定测试框架输出后断言进程两条标准流没有命令正文、JSON、帮助或错误泄漏。只用临时目录与本地替身。

---

## 3. 实施顺序与全量验证门禁

1. **Task 1**（依赖锁定与 `dependency_graph` 扩展）→ 必先完成，解锁 `arbitrate-tui` 外部依赖。
2. **Task 4**（`pathop` UNC 和 Unicode 比较 + `Tracker::reset`）→ 依赖 Task 1 确定的 Unicode 实现，完成后解锁 Task 5。
3. **Task 2**（`arbitrate-tui` Inline 终端、Elm 骨架、事件循环、端口与 `TestBackend` 驱动）、**Task 5**（`SessionRuntime` 交互扩展，依赖 Task 4 的 `Tracker::reset`）、**Task 6**（`args` + 子命令缓冲输出）可并行或按序推进。
4. **Task 3**（Markdown 与代码高亮 Spike + `D21` 回写）依赖 Task 1 与 Task 2 的 `TestHarness`，完成后锁定全阶段渲染选型。

**Spike 实测与依赖证据**。根 `arbitrate` 仍使用 M2 入口，现有 `cargo check --workspace` 和根产物的 ELF 检查不能证明 TUI 已实际链接。

- Task 2 交付 `cargo run --locked -p arbitrate-tui --example inline_spike` 可运行原型。Task 3 用相同目标实际调用 Markdown 和高亮器。提供非交互的 `--smoke` 路径，经内存后端执行真实渲染和提交，不读取真实用户数据或调用外部服务。记录实际平台和结果，三平台完整终端手测仍归 Plan 5。
- 在 Linux CI 现有 musl 步骤中保留根产物检查，追加 `cargo build --locked -p arbitrate-tui --example inline_spike --target x86_64-unknown-linux-musl`，对 `target/x86_64-unknown-linux-musl/debug/examples/inline_spike` 用相同的 `readelf -lW`、`readelf -dW` 检查并执行 `--smoke`。选型和依赖变化后复跑，记录 Linux `cargo deny --workspace --locked check` 结果。
- 签收前在本文末尾单列实施覆盖，按评审记录的映射补记实际 Rust 用例和平台结果。未运行项明确注明，不以计划中的预期代替证据。

**合并前必跑门禁（在 `arbitrate-rs/` 根目录）**：
```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --all-features --locked --test dependency_graph -- -q
cargo test --workspace --locked -- -q
```
推送至远端分支后，须确认 **Linux / macOS / Windows 三平台原生 CI 全绿**（尤其 Linux `cargo-deny` 与 `x86_64-unknown-linux-musl` 静态构建及 `readelf` 无 `PT_INTERP`/无 `DT_NEEDED` 检查）后再提交 PR 合入 `main`。

---

## Review Status

- 状态：**已通过（已冻结）**，2026-12-17。
- 计划基线：`r3`，正文 SHA-256 为 `7383b60fe4e28806503b3d88d5a173bd4af94b0e29953a4d5fc96cf222bcd3aa`。从首行至 §3 末行，含该行换行，不含评审记录前的空行和分隔线。后续实施覆盖、进度及结果不计入正文。
- 本次阶段：增量评审。已核实原 `r2` 正文 SHA-256 为 `04dd477749866c0303fadd4417b7aa9371d06da2c8bde6c305a552cb24fc5f83`。原记录引用的 M3 r2 与已合入的 r3 不一致，按实际阶段契约及关联源码复核。
- 常规预算：完整评审 2/3，首次增量评审 2/2。本次第一轮核对差异并集中修正，第二轮复核关联任务、接口、测试可达性与交付门禁。无后续评审阶段。
- 评审基线：总纲 v2.9、M3 r3 §M3.0 和 §3.3、D01–D20、M2 Schema §2.5/§9.1、CLI 契约及延后登记。Rust `main @ a372cffe8906bee1480bc2c952bc496da65063f2`，本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。
- 功能覆盖与实施核对入口（以下均为计划验收场景）：
  - S1/S3：`internal/tui/{run,update_agent,chunk_test,approval_test,render_test}.go`、`src/cli/headless.rs` → Task 2 → `inline_loop.rs`、`contracts.rs`，覆盖 Inline、围栏、合流、取消、恢复及端口。
  - S2/S4a：M3 §M3.0、`internal/tui/view.go`、`docs/pitfalls.md`、`tests/dependency_graph.rs` 和 CI → Task 1/3、§3 → 依赖反例、`markdown_spike.rs`、实际链接的原型与 D21。
  - S4b：`internal/pathop/{pathop_common,pathop_test}.go`、`cache.rs` → Task 4 → `pathop.rs`、`cli_install.rs`、`cache.rs` 的路径判等与共享统计复位。
  - S4c：`internal/tui/commands_test.go` 的 TestNew、TestBranch、TestCompact 系列，`mode_test.go`、`update_agent.go` 和 `cmd/seek/main.go` → Task 5 → state 写入故障用例及 agent 的 `session_runtime.rs`。
  - S4d：`internal/tui/commands.go` 与 Rust `args.rs`、`subcommands/{skill,memory,hooks}.rs` → Task 6 → `cli_subcommands_buffered.rs` 及原 CLI 集成用例。
  - 技术栈和持久化差异沿用 M3 §4 与 D08/D10。产品接线及延后项按本文 §0 归 Plan 2–5 和 M4，未提前实施。
- 完整评审覆盖及复核：已完成。继承 r2 中 PR1-01 至 PR1-11 的有效结论。涉及 PR1-02、04、06、08、10、11 的具体方案以本次修正为准。
- 已解决 P0/P1：
  - **PR1-12（P0，Task 5）**：`commands.go:306–354` 要求重建失败保留旧状态，`session/store.rs:143–185` 的 create 只发布首行。已按 D08 区分新建与带历史的首次完整保存，核对失败保留父锁、无空子会话和可继续提交。
  - **PR1-13（P1，Task 4/5）**：按 M3 r3 修正 Windows Unicode 比较与无盘分支限制，核对生产、注入后端和三目录验收。
  - **PR1-14（P1，Task 5）**：按 `tools/session.rs`、`hooks/shell.rs`、`plan_bridge.rs`、`memory_hook.rs` 修正公开结构体兼容、动态身份、检查点和重置顺序。按 `agent.rs` 与 `session/model.rs` 补齐预测防过期和分叉首存元数据。
  - **PR1-15（P1，Task 1–3、§3）**：对照 S1–S3、`chunk_test.go` 和现有根二进制依赖，补齐实际链接、信号退出、满队列取消、长围栏及窄屏单元格验收。
  - **PR1-16（P1，Task 2/6）**：按 `skill.rs:116–137,1009–1013`、`hooks.rs:63–91` 明确 JSON 与解析诊断的捕获、异步 writer 约束、真实流泄漏及 Send 验收。
- 未解决 P0/P1：无。延后 P2：无。
- 最终开工结论：**具备开工条件**。本次仅静态评审，实施须另行授权。


---

## 实施覆盖与本地验收记录

> 按 §3 与 Review Status 映射补记实际 Rust 测试用例与本地实测结果（不改动冻结正文 `r3`，正文 SHA-256 保持 `7383b60fe4e28806503b3d88d5a173bd4af94b0e29953a4d5fc96cf222bcd3aa`）。

### 1. 行为覆盖映射（上游/契约 → 实际 Rust 测试用例）

| 工作项 | 映射来源 | 实际 Rust 测试与产物 | 本地实测结果（macOS `aarch64-apple-darwin`, `rustc 1.90.0`） |
| --- | --- | --- | --- |
| **Task 1（S4a）依赖锁定与依赖图门禁** | M3 §M3.0、`tests/dependency_graph.rs`、CI | `Cargo.toml` / `Cargo.lock`、`crates/arbitrate-core/Cargo.toml`、`crates/arbitrate-tui/Cargo.toml`；`tests/dependency_graph.rs`（含 `synthetic_forbidden_workspace_c_sys_is_detected` 及默认/`--all-features` 纯层与 C-sys 校验） | `cargo test --workspace --all-features --locked --test dependency_graph -- -q`：**9 passed, 0 failed** |
| **Task 2（S1 + S3）Inline 运行时、安全恢复、Elm 与端口** | `internal/tui/{run,update_agent,chunk_test,approval_test,render_test}.go`、`src/cli/headless.rs` | `crates/arbitrate-tui/src/{terminal,elm,loop_driver,ports,test_driver,lib}.rs`、`examples/inline_spike.rs`、`.github/workflows/ci.yml`；`crates/arbitrate-tui/tests/inline_loop.rs`（`inline_dynamic_height_grow_and_shrink_leaves_no_artifacts`、`oversized_live_stream_commits_chunks_within_terminal_height`、`select_loop_cancels_in_flight_approval_without_deadlock`、`select_loop_backpressure_and_m4_wake_stub`、`restore_terminal_best_effort_and_panic_hook_are_idempotent` 含隔离进程 `panic_hook_child_helper`、`buffer_to_lines_preserves_rendered_cells`）与 `crates/arbitrate-tui/tests/contracts.rs`（`ports_m4_slots_default_none_and_traits_are_object_safe`） | `inline_loop`：**7 passed, 0 failed**；`contracts`：**1 passed, 0 failed**；`inline_spike --smoke`（debug & release）：**exit 0 (`inline_spike: smoke ok (committed=3)`)** |
| **Task 3（S2）Markdown 与纯 Rust 高亮 Spike 及 D21** | M3 §M3.0、`internal/tui/view.go`、`docs/pitfalls.md` | `crates/arbitrate-tui/src/markdown.rs`（方案 A：`pulldown-cmark 0.13.6` + 零外部依赖轻量词法高亮器 + `unclosed_fence`）、`docs/DECISIONS.md` `D21`；`crates/arbitrate-tui/tests/markdown_spike.rs`（`markdown_matrix_respects_width_and_content`、`diff_block_applies_add_and_remove_styles`、`cjk_and_long_url_wrap_cleanly_on_resize`、`unclosed_fence_handles_backticks_tildes_and_nested_lengths`、`markdown_sanitizes_tabs_multiline_html_narrow_indent_and_literal_edge_cases`、人工逐行审阅的 `insta` 快照 `dark_80_composite` & `light_40_narrow_wrap`） | `markdown_spike`：**7 passed, 0 failed**；release 增量编译 `13.85s`，`target/release/examples/inline_spike` 体积 `1,908,864` 字节（`1.8 MiB`）；方案 B `syntect` 未触发 |
| **Task 4（S4b）`pathop` UNC 与 Unicode 比较 + `Tracker::reset`** | `internal/pathop/{pathop_common,pathop_test}.go`、`cache.rs` | `crates/arbitrate-core/src/{pathop,cache}.rs`、`src/cli/install.rs`；`crates/arbitrate-core/tests/pathop.rs`（`clean_windows_protects_unc_host_and_share_from_dotdot`、`windows_path_uses_unicode_simple_fold`）、`crates/arbitrate-core/tests/cache.rs`（`tracker_reset_clears_totals_and_last_across_shared_arc_clones`）、`tests/cli_install.rs`（`unicode_simple_fold_matching_in_process_and_user_path`） | `pathop`：**22 passed, 0 failed**；`cache`：**31 passed, 0 failed**；`cli_install`：**6 passed, 0 failed** |
| **Task 5（S4c）`SessionRuntime` 交互单写者锁、动态槽与无锁预测** | `internal/tui/commands_test.go`（`TestNew`/`TestBranch`/`TestCompact`）、`mode_test.go`、`update_agent.go`、`cmd/seek/main.go` | `crates/arbitrate-state/src/session/store.rs`（`create_committed_at` + 故障注入及内存前置校验单测）、`docs/m2-state-schema.md` §2.5、`crates/arbitrate-tools/src/tools/{skill,plan/artifact,snapshotter,bash,write,edit,session,mod}.rs`（`DynamicSessionSlots`/`assemble_session_with_slots`）、`crates/arbitrate-agent/src/{agent,plan_bridge,hooks/shell,session}.rs`；`crates/arbitrate-state/tests/session.rs`（`create_committed_at_publishes_full_child_allows_immediate_append_and_guards_lock_and_exists`）、`crates/arbitrate-tools/tests/dynamic_slots.rs`（5 用例含 M2 结构体字面量编译兼容）、`crates/arbitrate-agent/tests/session_runtime.rs`（`compact_session_preserves_snapshot_forks_child_and_seals_tracker`、`fork_session_publishes_child_before_releasing_parent_lock_and_updates_shared_slots`、`reset_for_new_preserves_session_on_failure_and_reloads_skills` 含 D10 三目录双基线、`record_prediction_rejects_stale_results`、`dynamic_runtime_accessors_and_interactive_callbacks`、`session_switch_error_recovery_and_active_guards`） | `arbitrate-state` lib **162/162** + `session` **25/25**；`arbitrate-tools` `dynamic_slots` **5/5** + `snapshotter` **7/7** + 全套通过；`arbitrate-agent` `session_runtime` **24/24**（含[增量评审](../../reviews/m3-plan1-spike-foundation-code-review.md)新增的 3 项取消时序测试） |
| **Task 6（S4d）CLI 子命令与 Flag 解析缓冲捕获** | `internal/tui/commands.go`、`src/cli/{args,subcommands/*}.rs` | `src/cli/args.rs`（`parse_leaf_to`/`parse_leaf_with_to`）、`src/cli/subcommands/{mod,memory,hooks,skill}.rs`（`run_with_io`/`run_captured`）；`tests/cli_subcommands_buffered.rs`（含 `Send` 编译断言与 `--nocapture` 隔离测试子进程真实标准流零泄漏验证）及 `tests/{cli_skill,cli_subcommands,cli_contract}.rs` | `cli_subcommands_buffered`：**4 passed, 0 failed**；`cli_skill` **8/8**、`cli_subcommands` **9/9**、`cli_contract` **9/9** |

### 2. 本地门禁与三平台原生 CI

- **已在本机（macOS `aarch64-apple-darwin`）实跑并通过**：
  - `cargo fmt --check --all`：exit 0
  - `cargo clippy --workspace --locked -- -D warnings`：exit 0
  - `cargo test --workspace --all-features --locked --test dependency_graph -- -q`：9 passed, 0 failed
  - `cargo test --workspace --locked -- -q`：exit 0（全 workspace 0 failed）
  - `cargo run --locked -p arbitrate-tui --example inline_spike -- --smoke`（debug 与 release）：exit 0
  - `git diff --exit-code a372cff -- assets/webfrontend.html assets/LICENSE assets/NOTICE tests/fixtures/events`：exit 0（冻结资产与事件 fixture 零字节变更）
- **实现 `ff800f5` 的原生 CI `49977542766` 通过**。Linux、macOS、Windows 均通过格式、严格 Clippy 与全工作区测试，另有以下平台专项检查通过，详见[归档](../../archive/m3-plan1-spike-foundation/README.md)。
  - Linux `cargo deny --workspace --locked check`
  - Linux `x86_64-unknown-linux-musl` 静态构建（`arbitrate` 与 `arbitrate-tui --example inline_spike`）、`readelf -lW` / `readelf -dW` 无 `PT_INTERP` / 无 `DT_NEEDED` 检查及 musl 产物 `--smoke`
  - Windows 原生工作区构建。PATH 测试使用替身，未修改真实注册表或用户 PATH。
