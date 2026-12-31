# Code Review Status

- 状态　已通过（正式评审和独立全量复评均已完成）
- 目标　[M5 Plan 4](../superpowers/plans/2026-12-31-m5-plan4-dream-benchmark.md)，按[代码评审 V1.4](../workflows/code-review.md)执行。冻结正文按计划约定还原复选框后 SHA-256 为 `68138d2a425a408a9e4cac00c37767da37457dfecacd979abca5695b4f1f32a5`。
- 基线　`feat/m5-plan4-dream-benchmark`，实施前 `58cc11956052afc3ffd463a50b8940e7f859ecfd`。20 个未提交 Rust 文件，含跟踪差异及新增文件。按仓库相对路径排序，逐项连接路径、NUL、文件 SHA-256 小写十六进制及 LF 后计算 SHA-256。首评起点 `f4c9bbf74045a773dad1718af71770336bf991336a505031cf59a3382ec51343`，正式通过版 `85817d757773fa5dee94d102b8186cdab32b90c20125b80543f427bf569d25aa`。文档不计入代码摘要。
- 轮次　正式完整评审 2/3，独立全量复评 2/3，分别计轮。正式评审中，第一轮沿生产入口核查、复现和修复，第二轮重新核对 T1–T7 的契约、实现、集成、测试和门禁。
- 本地依据　[迁移表 M5.3 批 C](../MIGRATION.md)、[阶段规格](../plans/m5-surfaces.md)、计划 §3 和实施与行为覆盖记录。本机 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`，仅静态阅读。

## 正式评审

| 任务及上游锚点 | 实现和验收 |
| --- | --- |
| T1–T2，`internal/memory/dream{,_test}.go`、`cmd/seek/dream.go`、Soul 维护与会话列表 | [Dream](../../crates/arbitrate-agent/src/dream.rs) 与 [手动入口](../../src/cli/dream.rs) 核对请求、来源、预览、会话尾部及原子维护。补充 [cli_dream](../../tests/cli_dream.rs) 的 503 重试、大小写重复来源淘汰、两次子进程合并后晋升，保留临界日期和预算测试。 |
| T3，`internal/memory/{hook.go,cadence_test.go}` 和 `main.go` 的根会话接线 | **P4-CR-01 · P1 已修复**。[自动观察者](../../crates/arbitrate-agent/src/dream_auto.rs) 原先固定初始客户端，切换到其他提供商再新建会话仍会重置计数，反向切换漏触发。改为每次 SessionStart 读取当前车道，取得客户端后释放读锁，再处理计数和后台任务。[双向切换用例](../../crates/arbitrate-agent/tests/dream_auto.rs) 修复前观察到 1 被重置为 0，修复后通过。损坏文件继续遵循 Rust Schema，保持原字节。 |
| T4–T6，`cmd/seek/benchmark{,_test}.go`、`internal/cache/cache.go` 和 `main.go` | [报告](../../src/cli/benchmark.rs)、[独占副本](../../src/cli/benchmark/workspace.rs)、[会话与账本](../../crates/arbitrate-agent/src/session.rs) 核查逐轮发布、恢复、第五轮快照、流错误与进程状态。实际六轮脚本断言整体 70%、第六轮 20%，按整体门槛通过。 |
| T5，源工作树保护 | **P4-CR-02 · P1 已修复**。构建子进程继承 `GIT_TRACE` 后，即使只在副本运行 `git status` 也能向源仓库未跟踪文件追加日志。[隔离测试](../../tests/cli_benchmark_isolation.rs) 已复现，SessionBuilder 在评测专属环境清空 Git 跟踪及标准流重定向，复测源文件字节、索引和副本清理通过。 |
| T6–T7，`main.go` 运维入口与各交互车道 | [分发](../../src/cli/mod.rs) 及 [headless](../../src/cli/headless.rs) 核对凭据、只读预检、独占恢复、临时授权、取消和结束。关联回归含 RPC、ACP、TUI、无人值守、启动调度和无盘路径。真实模型、阶段汇合分别归 M6 和 M5 Plan 8。 |

重写边界已核查。新增执行路径使用 Rust、本地 Git 及锁定 Cargo 命令。工作区清单、锁文件、构建和分发配置、冻结资产无改动。验证环境 PATH 无 Go，未运行上游程序，未接入历史归档或本机 Seek。旧目录仅作隔离测试诱饵。用户入口保留 `arbitrate` 和既有协议、环境变量。

## 本地门禁

macOS 26.6 arm64，Rust 1.90.0，默认 feature。Cargo 编译、Clippy 和测试使用 `--config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N`。修复后重新执行以下命令，均退出 0。

- `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings`、`git diff --check` 通过。
- `cargo test --workspace --locked --no-fail-fast -- -q` 通过，摘要合计 2,245 通过、0 失败、9 忽略。含 cli_dream 9、dream_auto 2、memory_soul 11、cli_benchmark 10、cli_benchmark_isolation 4、session_runtime 42、cli_contract 11、cli_scaffold 12、cli_acp 9、cli_rpc 14、cli_tui 19、dependency_graph 10。未触发超时。
- 9 个既有忽略项为 2 个 Windows 升级专项、1 个 release 调度冷启动、2 个 fixture 或 Unicode 表再生成、4 个在线冒烟。均不属于本次离线必验范围，未执行。

正式评审通过后记录“待独立复评”，以正式通过版为复评起点。

## 独立全量复评

第一轮由两名未参与首评的评审者分查 T1–T3、T4–T5，均覆盖 T6–T7 和调用链。先按冻结计划、本机锁定源码、实现和测试作独立判断。主评另用真实二进制、合成凭据、只读空数据目录和管道输入检查四组入口。Dream 胜出且无项目时退出 0，无效续作、未知任务、非 Git 目录分别退出 1，均无 stdout、无新文件。

第二轮由主评从用例反查契约、生产接线和失败路径，再与首评交叉核对。重点确认 Dream 只读与显式写入、提供商双向切换、任务回收、Benchmark 构建环境、账本提交前缀、截断及取消。仅流内错误且数值达标时，报告为 `fail` 而进程退出 0，符合锁定行为。无新增 P0/P1。计划实施记录保留开发时的历史摘要，复评起点与最终代码摘要均为上列 `85817d75…`。

复评前后实现、测试、fixture、依赖、配置、平台、工具链、target 和 feature 一致，仅更新本记录。按 §7.1 复用正式评审修复后的完整门禁，补查新增文件空白、链接和冻结摘要。无须增量或根因分析阶段。

## 推送后增量评审

- 第 1/2 轮，P4-CR-03。首个实现提交 `b13c151` 的[推送 CI 52974700790](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/52974700790) 中，Linux 和 macOS 通过，Windows 在 [cli_benchmark](../../tests/cli_benchmark.rs) 的 `no_save_resume_starts_fresh_and_validates_before_task_lookup` 失败。测试在持有会话排他写锁时抓取目录快照，Windows 拒绝读取被锁定的 `.lock` 文件，返回系统错误 33。
- 修复仅调整该测试的写锁生命周期。创建会话后释放写锁，取得基准快照后通过 `open_for_resume` 重新持锁，两个 CLI 子进程退出后再释放，比较包含锁文件的完整目录。保留无盘续作的只读、消息及用量断言。已核查 Dream 的同类快照在取样前释放写锁，无需修改产品或共享测试工具。
- 修复后 20 个 Rust 文件按上文算法计算的摘要为 `9d41c3da456d72ac723b4453ba27402d7b4ee009e7ea6d5c85ad143dc67fc28e`。在相同 macOS 环境下，单例精确复测 1/1 通过，重新执行上列全部本地门禁，全工作区 2,245 通过、0 失败、9 忽略。
- 原生复验通过，P4-CR-03 已关闭。实现提交 `afdf129bdfcf05e5223f219a89e1f103ae8b35d0` 的 [Windows 日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/52977826726/job/164029342286) 确认上述用例与独立的 `native_release_roundtrip` 均通过。

## 结论

正式评审、独立全量复评及修复后的本地增量评审通过。未解决 P0/P1、延后 P2 和未完成修复均无。[三平台原生推送 CI 与归档](../archive/m5-plan4-dream-benchmark/README.md)已完成。PR 集成与合并单独跟踪，阶段汇合和真实模型评测分别由 Plan 8 和 M6 执行。
