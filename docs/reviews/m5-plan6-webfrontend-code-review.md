# M5 Plan 6 WebFrontend 代码评审

## 状态和基线

- 状态　已通过（正式完整评审 2/3，独立全量复评 3/3）
- 规范　[代码评审 V1.4](../workflows/code-review.md)。[冻结计划](../superpowers/plans/2027-01-01-m5-plan6-webfrontend.md) 正文还原复选框后 SHA-256 为 `9a6236997a207b399632390ccd7675ea6cd1efd00771daa151b53030c6d2dde9`，与 Review Status 一致。
- 范围　`feat/m5-plan6-webfrontend`，实施前及当前 HEAD 均为 `417ec49544ed683f8c4e90e260d61bcdaab5169f`，已含 Plan 2、5。相对 HEAD 的 5 个已跟踪修改和 13 个新增 Rust 文件，按路径排序后逐项连接路径、NUL、文件 SHA-256 小写十六进制、LF，计算整体 SHA-256。计划与本记录不计入。
- 评审入口　`7457cd8348b2de9883b0ba8f48212827fc4bf9e9d9af8dfb8301548b33dde52b`。正式通过基线 `7b737a5ab617204b92e422fa8df05207996cb97f895c06a5df4a4f0be0c4aaf4`。
- 正式完整评审 2/3。第一轮按 T1–T7 审查设计、实现、异常路径、上下游及用例，补充只读交叉检查。第二轮复核全部维度、修复和回归范围，补齐双通道订阅断言后完成最终验证。未启动增量或根因分析。

## 任务和验收覆盖

本机 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`，按本机路径覆盖只读核对。具体上游场景和 Rust 用例沿用计划 §3、§5。§5 的开发结果仅对应评审入口，本记录给出评审后结果。

| 任务 | 上游与实现核查 | 评审后验证 |
| --- | --- | --- |
| T1–T2 | `webfrontend.go`、Auth、Static 与对应测试，对照 `web.rs`、`web_auth.rs`、`web_static.rs`。检查监听范围、原子发布、重启、Host、同源写闸、换票、冻结字节、CSP 及压缩。按存储规范 §13 对既有短值或读取错误硬失败。 | Web 单测及回环 HTTP 通过，含并发首启、端口占用、退出码 2、SSE 协商和横幅换票。 |
| T3–T4 | Conv、Cmd、Stream、UsageBar 对照会话解析、绑定、入队和 `web_stream.rs`。追踪 Router → Executor → 每请求发送端 → 权威终答，检查失败、取消和文本先于播报。普通指令使用原前端，保留 Plan 5 的会话读取顺序。 | 满队列取消、分块、重启、慢标签、心跳、计费与真实 Rust 子进程联调通过。重叠请求在执行器释放锁后交错，分别关闭各自的 run。 |
| T5 | RPC、Friction、WebMethods 对照 `web_rpc.rs` → Plan 2 的 `dispatch_asset` 和只读方法表。 | 认证、通知、空值、1 MiB、错误信封及 12 方法 HTTP 调用通过，查询前后文件树和内容一致。 |
| T6 | Subagents、Topic、Transcript、PanelE2E 对照 `web_subagents.rs`、`web_topic.rs`、Follower、SessionBuilder 与冻结页面。 | 六状态、末条回复、首订阅预折叠、队列溢出、退订、跨项目和聊天共存通过，含真实后台任务。 |
| T7 | Voice Attach、上传及发送对照挂载、原始请求、WebPush、serve 排空。 | 替身上传、三类推送、文字流互不干扰及停机通过。实际 CLI、设备、ASR/TTS 由 Plan 7 承接，浏览器手测归 Plan 8，在线实测归 M6。 |

**重写边界**　核对依赖清单、锁文件、构建与 CI、命令分发、资产和实际调用链。未新增依赖、构建步骤、Go 代码、工具链、运行时或旧数据兼容路径。验证环境 PATH 无 Go，测试仅使用 Rust 自启动替身、临时数据和回环端口，无本地 Seek 运行依赖。`Paths` 和 BindingStore 仍走 Rust 数据根，保留 Web 协议标识，产品命令仍为 `arbitrate`。HTML、LICENSE、NOTICE 原始字节未修改。

## 问题和复核

- R6-01 · P1 已解决。原 `web.rs::message` 等待 EOF 或 64 KiB，完整对象到达后若分块上传仍未结束，消息无法入队。按 T3、`handleMsg` 改为有界扫描首个对象，处理字符串、转义及嵌套，字段和 JSON 合法性仍交由 serde 验证。`first_message_is_accepted_before_chunked_upload_finishes` 修复前等待入队失败，修复后不发送结束块即可入队。64 KiB、坏体和满队列断开用例复核通过。
- R6-02 · P2 已解决。协商 gzip 的 SSE 缺失 `Vary`。真实连接断言复现后，`web_static.rs::prepare_headers` 同时供普通响应及流使用。复核 CSP、Vary、无压缩和逐帧读取。
- R6-03 · P2 已解决。原横幅按上游直接拼入既有 token，遇到查询分隔符会换票失败。按 T1–T2 对查询值作百分号编码，默认生成的 hex 不变。回环实测含 `+&#%` 的 URL 由匿名 200 恢复为 303，Cookie 保持原值。
- R6-04 · 测试补强。按 `TestWeb_TopicConvCoexistence`，`subscription_pins_project_and_notified_only_changes_the_snapshot` 通过一条已知聊天回复核实普通标签没有先收到任务事件、旧项目和重连后的标签仍可接收本会话聊天，取代仅等待 100 ms 的负向推断。
- 未解决 P0/P1　无。无临时调试改动或待清理半成品。
- 延后 P2　R6-05，极慢或失去响应的文件系统可能拖长 topic 停机等待。当前实现等待在途读盘完成并回收任务，常规文件测试无阻塞。保留既有 serve 排空上限，不拆离读盘任务。另有非门禁的既有 ACP 测试告警，见下节。

## 正式评审最终验证

2027-01-01，macOS arm64，Rust 1.90.0，默认 feature。Cargo 使用 `--config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N`。所有下列门禁在第二轮修改后执行，退出码均为 0。

- `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings`、`git diff --check HEAD` 通过。额外对 surfaces 库及四个 Web 集成测试目标和 controlplane_router 执行严格 Clippy 通过。
- `cargo test --workspace --locked --no-fail-fast -- -q` 通过。223 个二进制及 9 组文档测试，标准汇总 2314 通过、0 失败、9 忽略。忽略项分布在 arbitrate 库 2、cron_idle 1、fixture_manifest 1、m2_acceptance 1、arbitrate_deepseek 库 1、smoke_manual 2、opencode_smoke_manual 1。四个静默自定义入口 cron_process、controlplane_executor、controlplane_router、sandbox_trampoline 成功退出，未计入标准汇总。
- 全量含 surfaces 库 25、controlplane_web 9、controlplane_web_panel 6、controlplane_web_rpc 2、controlplane_web_stream 4、controlplane_serve 11、rpc_assets 19、dependency_graph 10 等。另执行 `cargo test --locked -p arbitrate-surfaces --test controlplane_router -- web_router` 核对四项自定义用例均运行并通过。Web 新增用例共 42 项，含 17 项模块单测。
- 开发阶段额外尝试的 surfaces `--all-targets` 严格 Clippy 命中 `tests/acp_headless.rs:83` 的既有 `type_complexity`。已对照 HEAD 原文件，该测试未改动且不引用本次接口。该命令超出 §4 和 CI 规定的 Clippy 范围，未记为通过。未调整产品或测试期限，无最终门禁超时。

## 独立全量复评

起点为正式评审通过时的 `7b737a5a…`。独立全量复评 3/3，单独计轮。两位未参与首评的评审者分工覆盖 HTTP、RPC、语音挂载及事件流、路由、任务面板与跨平台替身。第一轮从冻结计划、本地锁定源码、测试和实际调用链分别判断，第二轮与首评记录交叉核对，第三轮复核下列修复及其关联影响。主评核实跨模块行为、问题分级并执行验证。无增量、根因分析或再次增量评审。

- I6-01 · P1 已解决。既有 token 满足存储 §13 但含分号、反斜线或中文时，首跳原先报 500。R6-03 的查询转义仅覆盖 URL。现由 `web_auth.rs::cookie_value` 在签发和 Cookie 鉴权时使用一致的安全表示。普通 token 仍直接使用原值，无法直接写入 Cookie 的值以及以保留前缀 `~b64.` 开始的值使用该前缀加无填充 URL-safe Base64，避免不同 token 对应同一 Cookie。只改变 Cookie 传输表示，磁盘、查询、Bearer 及写闸仍使用原值。实测首跳 303、Cookie 读取 200、截断值 401、缺写闸 403，保留磁盘原值。
- I6-02 · P1 验收缺口已解决。原有直接释放订阅的单测及全局停机测试无法证明服务运行中真实断连能结束最后一个 follower。新增 `disconnect_unregisters_both_channels_before_server_shutdown`，通过真实 TCP 与 Hyper 连接确认首帧后聊天、项目组和轮询任务均存在。关闭客户端，等待连接自然退出及两维订阅和轮询任务归零。复用监听器重订并再验一次，最后才整体关停。计数仅在测试配置下可见，未发现实际泄漏。
- I6-03 · P2 已解决。原先分块上传空数组且不发结束块时，错误响应也会等待。修正 `web.rs::message` 的顶层类型检查。新增 `non_object_message_does_not_wait_for_more_chunks` 在修复前等不到响应，修复后收到 400，入口无消息。两项分块复现均为新增测试在修复前命中断言期限，未放宽期限或靠重跑取通过。
- 最终工作区摘要 `9639afb7927706a181fd7d084e8662178ecdd5015e29b0b681be26ef3b35245f`，仍为 18 个 Rust 文件。第三轮两位独立评审者复算一致。正式评审与复评的全部适用维度已覆盖，未解决 P0/P1 为零。延后项沿用 R6-05 和原有 ACP 告警。

### 独立复评最终验证

- 在最终基线上重新执行前述格式、工作区 check、严格 Clippy、受影响目标 Clippy 与差异检查，均通过。平台、工具链、默认 feature 和 target 参数同正式评审。补查全部新增文件的行尾、相对链接和冻结摘要，通过。
- 首次工作区测试退出码 101。标准汇总 2316 通过、1 失败、9 忽略。唯一失败为 `crates/arbitrate-tools/tests/bgjob.rs:410` 的 `four_concurrent_process_jobs_have_independent_pipe_eof`，作业 0 约 4.6 ms 后返回 Exited、状态值 9、输出空。该值来自 `waitid` 的 `si_status`，仅据此无法确定原因。该 crate、依赖清单和锁文件相对 HEAD 无变化，未调用 Web 前端。与 [M2 Plan 5 既有 P2-01](m2-plan5-tools-mcp-code-review.md) 的症状相似，根因未明，保留为 P2 风险。
- 一次受控定向复测 `cargo test --locked -p arbitrate-tools --test bgjob four_concurrent_process_jobs_have_independent_pipe_eof -- --exact` 通过 1 项。随后在同一基线按原参数完整执行 `cargo test --workspace --locked --no-fail-fast -- -q`，退出码 0。原工作区 bgjob 二进制 10/10 通过。223 个二进制、9 组文档测试，标准汇总 2317 通过、0 失败、9 忽略，忽略项分布和四个静默目标同正式评审。未改动后台作业、断言或超时。
- 最终 Web 相关测试共 45 项，含模块单测 18、HTTP 11、面板 6、RPC 2、事件流 4、路由联调 4。单独执行 `--test controlplane_router -- web_router` 确认四项通过。未与全量结果重复相加。

## 结论

正式评审通过后按原基线启动独立复评。独立复评修复及第三轮复核完成，最终基线通过本地代码评审。无未完成的评审修复或临时调试文件。三平台原生 CI、PR、合并与阶段签收均未执行，浏览器手测待 Plan 8。
