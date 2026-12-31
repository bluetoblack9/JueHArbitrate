# M5 Plan 2 代码评审记录

- 状态为已通过。正式评审和独立全量复评均通过，本地验收无未解决的 P0/P1。
- [冻结计划](../superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md) 的正文按计划约定归一化后，SHA-256 为 `86f539119018a3153e6b3e20bd6f0b689362d373ac8460bc27be2262d80721dd`。锁定本地 Seek 为 `cb27b90d2979f5f840526100b28ade586d034df9`，静态核查时该仓库无改动。
- 2026-12-31 核实实施基线、当前 HEAD 和远端 main 均为 `38a542aab78c138c754602d570de5d39cff09506`。正式评审开始时 561 个 Rust 与构建输入摘要为 `831bf28d4364fa899b0ab476424649d2a4cb499f87b8768bc0d3566d24fece8c`，修复后为 `ccf0920b7048b088064363a83d1bcb05fa2a917bc0d9b20a4380c38de139646f`。输入包含全部受跟踪和非忽略的新增 Rust 源文件、各 Cargo 清单、锁文件、工具链及 .cargo 配置。
- 正式评审通过时相对 HEAD 的 32 个改动文件（含新增实现、测试和计划，排除本记录）摘要为 `e04c1408b6b9af8c89c12676e31df96f8c58423ea4d410d25576894d56d64ed2`。两种摘要均将仓库相对路径按字节升序排列，对各路径、单个 NUL 和该文件 SHA-256 原始 32 字节依次拼接，再计算整体 SHA-256。
- 正式完整评审 2/3。第一轮按 CLI 和资产面分工只读核查，主评复核跨层问题、修复并执行定向验证。第二轮复核 T1–T7、风险、测试有效性和上下游回归。无待处理的 P0/P1，未启动增量或根因阶段。
- 独立全量复评 3/3，起点为上述 32 个文件的正式评审摘要。两位未参加首评的评审者分别从 CLI、stdio 和资产入口核查计划、锁定源码、实现及测试，第二轮对照首评记录复核。主评确认并修复 P1-06，第三轮定向复核输入失败、正常 EOF、主动取消、写失败和 ACP 参数隔离。未启动增量或根因阶段。
- 独立复评通过时，561 个 Rust 与构建输入的最终摘要为 `99c0675ec9aca31c5f26f4b74ffd094a1f75c7e5879d634f059dd49e5ec16365`，32 个变更文件的最终摘要为 `36576d8c4c565dc8b5a97b40e89f13f11600c1cac414296ed966d092fdeba624`。最终门禁前后核实源码及测试一致，计划只更新实施状态，冻结正文摘要未变。

## 契约与覆盖

| 本地 Seek 与任务 | Rust 实现与验证 |
| --- | --- |
| T1 · `cmd/seek/main.go`、`internal/keyscli` 及同包测试 | 根 CLI 预分发和 `subcommands/keys.rs` 复用 core 键位模型。实际进程验证帮助、错误流、退出码、覆盖、JSONL 和数组。cli_keys 3 项、cli_contract 10 项、cli_scaffold 11 项通过 |
| T2 · `internal/rpc/registry.go`、`internal/controlplane/webfrontend_rpc.go` 与信封测试 | `rpc/asset.rs` 与 `rpc/methods/mod.rs` 复用现有 Registry。通知零调用、原始 id、并发、空根、分族故障及读权限由 contracts 和 rpc_assets 验证 |
| T3 · `internal/rpc/methods/{session,stats}.go` 和同包分页、并发追加、费用与摩擦测试 | `methods/{session,stats}.rs`。标题、头与消息分读、工具结构、末尾半行、受控并发追加及分页由 rpc_assets 验证。固定时刻价表单测区分查询估算和 D04，cli_rpc 在真实写入后查询同一仓库并核对文件不变 |
| T4 · `methods/{memory,project,hooks}.go`、`internal/memory/project.go`、`internal/hooksconfig/audit.go` 与同包测试 | 五族合计 12 项均通过真实注册调用。rpc_assets 共 19 项（含 groups），另有 state 的项目枚举和 agent 的 hooksconfig 13 项。项目错误隔离、只读共享锁、无信任写入或执行、时间与项目过滤先于截尾。原有严格读取行为保留 |
| T5 · `internal/rpc/server.go` 与 TestServer 系列、`pkg/agent/agent.go` 截断路径 | surfaces 的 `rpc/stdio.rs`、codec 与 agent 提交策略。rpc_stdio 9 项、session_runtime 40 项及模块测试通过，覆盖 4 MiB 边界、错误后继续、首次发布、冲突、截断历史、计数及锁释放 |
| T6–T7 · `cmd/seek/main.go::runRPC` 和启动优先级 | `src/cli/{mod,headless,rpc}.rs`，cli_rpc 最终 14 项覆盖真实进程、TTY 回环、工具增量、权限、只读恢复、调度门控及中断。共享入口已对照 main，沿用冻结计划 §1.1、§3 与实施记录的交接。Plan 6 负责 HTTP，Plan 7 负责 serve，Plan 8 复验组合 |

依照用户确认，以锁定源码裁定 stdio 报文、无保存列表和查询时费率，已同步 [M5 拆分](../plans/m5-surfaces.md)。运行与测试使用 Rust 和自有临时数据。当前命令环境 PATH 未发现 Go，无新增 Go 调用、旧目录读取、历史数据导入或本地 Seek 运行依赖。旧目录仅用作负例。清单、锁文件、构建脚本、CI 及冻结的三个资产均未改动。根 dependency_graph 10 项、assets 5 项通过，命令及诊断为 `arbitrate`。

## 问题与处理

| 编号 | 复现与修复 | 验证 |
| --- | --- | --- |
| P1-01 | 客户端保留管道并停止读取，Tokio 阻塞写让进程在 SIGINT 后 15 秒内无法退出。`src/cli/rpc.rs` 改由进程专用线程逐帧写入，flush 等待写入结果，取消无需等待操作系统解除阻塞 | cli_rpc 的真实管道背压、stdin 保持打开时中断及 rpc_stdio 写失败均通过 |
| P1-02 | 首次发布冲突后，关闭会删除同 ID 的其他会话检查点，工具也可能先行执行。`agent.rs` 和 `session.rs` 在首次工具派发前检查已存在的会话及锁，仅持有 writer 才清理检查点。发布时仍在独占锁内判重。预检不预留 ID，不能回滚预检后已经执行的工具 | 先复现哨兵丢失及 ToolExecStart，再验证哨兵保留、未创建清理锁、已占用 ID 不执行工具，成功发布仍可续作 |
| P1-03 | stdio 列表将年份 10000 作为诊断串发出。两条协议共用检查后的时间投影，失败返回 -32603 | cli_rpc 验证错误后同连接仍可调用 info |
| P1-04 | 超过有符号索引上限的游标进入仓库查询，误报 -32001。按 `methods/session.go` 的有符号整数范围解析，拒绝负值及溢出 | rpc_assets 对 2 的 63 次方等非法输入验证 -32602 |
| P1-05 | 补齐 §3 覆盖。新增真实 think 的推理和文本增量、同仓库成本与账本、追加过程中分页、权限快照及旧目录诱饵 | 定向与完整门禁均通过 |
| P1-06 | 独立复评发现 stdin 线程读失败后，服务仍在等待模型，可能执行已排队的请求。改为先发布原始错误，再取消连接，等待 Agent 排空。正常 EOF 不触发取消 | UnixStream 和本机 SSE 替身先复现服务端未收到断连，再验证在途请求取消、无排队回复、无首次提交、报告原始读错误。另补无显式 provider 和 model 时的 ACP 隔离 |

### 延后 P2

- P2-01　手工添加到消息的未知扩展字段若含超出 `serde_json::Value` 数值范围的数，页面投影可能失败或损失精度。当前 Rust DiskMessage 生成的数字在可表示范围内，普通附加字段已有回归。未来 Schema 增加此类数值前复核 Registry 的 Value 返回约定。此处遵守冻结计划的依赖和 feature 限制。
- P2-02　宿主主动取消与输入积压同时发生时，内部管道的写端可能先报断管，诊断有可能显示 stdin 断管。静态发现，未复现，仅影响诊断归因。取消、退出码和收尾不受影响，后续调整进程 I/O 时区分内部管道关闭与外部读错。

## 本地验证与集成

macOS 26.6 arm64、Rust 1.90.0。变更触及共享提交及关闭流程，升级为整个工作区。以下命令均返回 0。

```sh
cargo fmt --check --all
cargo check --workspace --locked --config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N
cargo clippy --workspace --locked --config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N -- -D warnings
cargo test --workspace --locked --no-fail-fast --config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N --test cli_rpc --test rpc_assets --test session_runtime --test rpc_stdio -- -q
cargo test --workspace --locked --no-fail-fast --config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N -- -q
git diff --check
```

- 正式评审定向 80 项通过。完整回归用时约 11 分 15 秒，205 个测试二进制、9 个文档测试目标。标准汇总 2,167 项通过、0 项失败、9 项默认忽略。忽略分布为根库 2 项，cron_idle、fixture_manifest、m2_acceptance、deepseek 库及 opencode_smoke_manual 各 1 项，smoke_manual 2 项。另有 cron_process 和 tools 的 sandbox_trampoline 以自定义入口退出码验收。
- 开发期装载等待、外层监控调整、临时目录沙箱差异及 bgjob 一次状态 9 见计划的本地回归记录。此次在仓库内的独立 target 使用非增量构建，产品和测试超时、断言及并发配置不变。未重现上述失败，未清理用户原 target，无遗留调试代码。
- 独立复评修复后，使用上方相同参数，将定向目标指定为 `--test cli_rpc --test rpc_stdio`，14 + 9 项通过。格式、Check 和严格 Clippy 再次通过。随后重新执行完整工作区命令，约 4 分 53 秒，退出码 0。205 个测试二进制、9 个文档测试目标，标准汇总 2,169 项通过、0 项失败、9 项默认忽略，忽略分布和自定义入口同上。保留仓库内独立 target 供后续验证复用。
- 独立复评通过时尚未执行三平台原生 CI、归档、PR、合并、阶段签收和额外手测。

## 冷启动时限增量复核（2026-12-31）

按用户指令在独立复评后增量复核 1 轮。针对实测约 28–29 秒的冷启动，单个 MCP 服务的默认发现期限改为 45 秒，工具调用仍为 60 秒。复核[时限表](../superpowers/plans/2026-12-30-m5-plan2-keys-rpc.md#冷启动时限调整2026-12-31)所列进程测试，保留就绪后的交互、取消和模拟卡死断言。失联服务串行发现时，每个服务最多额外等待 30 秒。

在 Plan 1 基线上，新增用例先因旧默认值 15 秒失败，修复后确认 45 秒默认值和显式 25 毫秒期限均有效。7 个定向目标共 67 项通过。格式、Check、严格 Clippy、差异检查和上述全工作区命令均通过，205 个测试二进制及 9 个文档测试目标，标准汇总 2,170 项通过、0 项失败、9 项忽略。未发现新增 P0/P1。

本轮 561 个 Rust 与构建输入摘要为 `a94d7f15bb6705c6e60e6375c81d472ebd6bec1b3d5d85a824e80fedd0c7eb35`，36 个改动文件摘要为 `5daec6a28bbaed8b47a86e67688e8e73f64220caefede9a058c23f423d57859a`，冻结正文摘要不变。

## 整合 Plan 3 后的增量复核（2026-12-31）

推送前发现 PR #37 已进入 `main`。基于 `49d92fd` 复核共享会话、帮助、CLI 分发和测试，解决 `src/cli/mod.rs` 与 `tests/cli_scaffold.rs` 的冲突。`is_acp_lane` 在 RPC 胜出时同时排除 ACP 环境默认值和 ACP 执行入口，保留普通 `acp` 的真实启动测试。此轮增量复核通过，交付基线为 `2e734a2acf3817b7d155bdff3b37c40b52efbce8`。

- macOS arm64 上格式、Check、严格 Clippy 及差异检查通过。按上述工作区参数运行 `cli_rpc`、`cli_acp`、`cli_scaffold`、`cli_keys`、`session_lane`、`session_runtime` 六个测试目标，80 项通过。
- 整合后首次完整回归 2,206 项通过、1 项失败、9 项忽略。`bgjob::foreground_head_tail_preservation_65k_overlap_and_128k_burst` 在 65 KiB 子进程退出后读到空输出。耗时约 6.48 毫秒，记录为 `Exited`、状态 9。Unix 实现只保留 `waitid` 的 `si_status`，无法据此判定具体退出原因。该路径没有触及 10 秒等待期限，未改其代码、断言或并发设置。与开发期相似现象一并保留为偶发风险。
- `cargo test --locked -p arbitrate-tools --test bgjob --config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N -- -q` 定向复测 10 项通过。按原命令补跑全工作区，原失败的测试二进制也通过。210 个测试二进制和 9 个文档测试目标，标准汇总 2,207 项通过、0 项失败、9 项忽略。验收前后 571 个 Rust 与构建输入摘要均为 `70793b79ab67c9a11d9ffb8dbeda849b590755a1e43045e713415825ccc5e20c`。
