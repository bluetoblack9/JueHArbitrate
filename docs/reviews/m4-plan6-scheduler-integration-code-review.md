# M4 Plan 6 调度接线与阶段验收代码评审

## Code Review Status

- **状态**　本地代码评审已通过。独立完整评审及复核已完成。后续签收决定见 [M4 阶段归档](../archive/m4/README.md)。
- **目标计划及冻结基线**　[执行计划](../superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md)按 Review Status 归一化后 SHA-256 为 `309c03a38586ca6a96424e3f9430fad3a6904f2c20bb2f229b64907fb64d216f`，8 项任务、15 组行为、27 处链接、35 个测试目标。评审未改动计划。
- **实施前基线**　`c79b47060b3644268708522c4575dbd4dbd16b15`。首次评审时 66 个变更文件，内容清单摘要 `bf14becbfd463cc9c2f1843ce42b18490474d13727db95030db08a9854ec3f99`。
- **首次评审终点及独立评审起点**　同一 HEAD，70 个变更文件，摘要 `f27d29b8d5d3550d5ddd4c8be81abbc537870d9c9f71941cfd215c26331deac2`。清单为 `git diff --name-only -z HEAD` 与 `git ls-files -zo --exclude-standard` 的并集，去掉本记录，路径去重后按字节排序。逐文件拼接路径、NUL、文件 SHA-256 小写十六进制、LF，对拼接结果取 SHA-256。
- **首次评审**　2026-12-29 完整评审，第一轮覆盖全部任务并集中修复，第二轮复核全部维度，第三轮定向修复交互测试并验证最终基线。
- **常规预算**　完整评审 3/3，首次增量评审 0/2。另行授权的独立完整评审 2/3，首次增量评审仍为 0/2。
- **当前代码基线**　同一 HEAD，73 个变更文件，按上面的算法计算摘要 `85d1edd0a978dc163931655bfd6df3773d855afbdc7514563d93bd0892d1242c`。

## 任务与验收覆盖

锁定本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。源码、同包测试和设计锚点沿用[计划 §3](../superpowers/plans/2026-12-28-m4-plan6-scheduler-integration.md#3-行为覆盖记录)。参照 [M4 §3](../plans/m4-orchestration.md#3-跨层契约与边界)、[决策](../DECISIONS.md)和 [Schema](../m2-state-schema.md)。

| 任务 | 交叉核查 | 对应证据 |
| --- | --- | --- |
| T1、T7 · I1–I4 | 核对 Plan 4 和 5 两份归档、合并基线及 subprocess 到 CLI、Request、驱动的调用。子工作报告按业务结果分类，父调度按退出码记账。通知由根宿主分别装配。 | routines_subprocess、cli_unattended、cron_process、goal、autopilot、autopilot_fleet、subagent |
| T2 · N1–N3 | routines 的平台通知、Webhook 与飞书。桌面策略独立，语音默认空槽，重试有上限。按应用 ID 共享令牌，配置同一应用的多个接收者须保持一致密钥。 | routines_notify、routines_webhook、routines_feishu、工具库内飞书测试、cli_cron |
| T3、T5 · C1–C3、C5 | routinescli 预分发、参数错误流、离线与探测、无盘隔离、信号作用域、子进程树回收、锁和结算，重启与损坏保护。 | cli_cron、cli_cron_integration、cli_cron_startup、cli_json_ndjson、routines_store、routines_tick、routines_trigger、cron_process |
| T4 · C4 | 从 SessionBuilder 到注册表、父子白名单交集、分析态、专用 Fleet 排除和一次性唤醒，沿用 D10/D11/D15。 | cli_tools_whitelist、dynamic_slots、registry_mcp、session_runtime、cli_session_nosave、wakeup_tool |
| T6 · U1–U2 | TUI 只读刷新，Started 到匹配的 Idle/IdleSynced 后按耗时与 Esc 门控，通知先于续轮和队列提交。 | 根库 cron_badge、TUI goal、contracts、status、inline_loop、cli_tui |
| T8 · A1 | 检查三平台模板、手册与系统调度边界，实测与语法检查分列。 | cron_templates、cron_idle、[待验表](../deferred.md#m4-收口核对) |

**重写边界**　Cargo.toml 仅注册 Rust 父子进程测试。Cargo.lock、构建脚本、CI、发布入口和冻结资产均无变更。检查调用、依赖树、配置与模板，未引入 Go 工具链、源码、模块或上游运行依赖。只读本地参考，不读取旧用户数据。沿用 Rust v1、UTC、`SEEK_*` 和 `arbitrate` 入口。Windows 桌面空操作沿用阶段契约，真实语音、Web 和 ACP 归 M5，M3 终端手测另列。

## 问题与修复

未发现 P0。以下 P1 均在原实现上复现。

| 编号 | 触发与影响 | 修复与回归 |
| --- | --- | --- |
| M4P6-C01 | 构造子进程后、真正启动前被取消，返回 Killed，消耗一次性任务或删除未执行的触发文件。 | `routines/{tick,trigger}.rs` 分开启动前和运行中取消，撤销未启动的记录，仅准入后消费触发文件。验证 cancel_after_build 和 cancellation_after_record_creation，也保留运行中取消用例。 |
| M4P6-C02 | 执行 schedule_wakeup 时有外部写锁，取消后仍等锁，解锁可能补写已取消的唤醒。 | `routines/store.rs` 与 `tools/wakeup.rs` 改为可取消的短尝试，持锁后复查取消，共用原子写事务。wakeup_tool 覆盖持锁取消与释放后成功。 |
| M4P6-C03 | 任务表读取跟随符号链接，命名管道可能阻塞只读徽章或启动扫描，影响退出。 | `routines/{flock,store}.rs` 复用非阻塞、拒绝跟随链接的打开方式并核对文件句柄类型。routines_store 覆盖链接与 FIFO。 |
| M4P6-C04 | 已有只读锁仍开放唤醒工具，显式指定该工具会进入模型请求。 | `arbitrate-agent/src/session.rs` 检查锁文件只读标志。cli_tools_whitelist 核对退出 2、锁权限不变且不创建表。 |
| M4P6-C05 | HTTP 307/308 第一跳被当作成功，接收端未收到 POST，探测可能误报。 | `routines/webhook.rs` 普通 HTTP 按最终响应判断，禁用自动 Referer，飞书凭据请求禁跳转。routines_webhook 核对跨端口正文、请求头、最终 503 和探测次数。 |
| M4P6-C06 | 高峰时段 80 列下，费率倒计时与默认 effort 挤掉低优先级徽章，导致 U1/U2 宿主测试随时间失败。 | `tests/cli_tui.rs` 脚本使用 `/effort off`，短模型名和原有断言全部保留。复测同一高峰时段的徽章、无锁、长短两轮和唯一订阅投递。 |

## 首次评审验证记录

macOS 26.6 (25G72)，arm64，Apple M4 Pro，Rust/Cargo 1.90.0。PATH 无 Go 工具链，网络测试使用本机回环替身。开发阶段工作区曾有 5 个失败目标，定向复测见计划实施证据。本次对修复后的基线另行验证。

- 通过　`cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings`、`git diff --check`。
- 通过　`cargo test --release --locked --test cron_idle -- --ignored --nocapture`，退出 0。2026-12-29 08:53 CST，平均负载 4.56 / 3.17 / 2.34，12 逻辑核，release 二进制 SHA-256 `2c39448f0cf5b5fc1b69d1f695b3be6e7603ff8d51f36d93e65d34745535b716`。90 个独立进程，3 组 p95 均不超过 1 秒。全新数据根的第一条为 880.203 秒，超过分钟周期，保留在统计中。不能据此确认实际服务首次触发的时效性，需随 T8 在隔离机观察。

```text
fresh-root samples=[880.203464459s, 7.203709ms, 14.502333ms, 13.953458ms, 13.890541ms, 8.892209ms, 5.417583ms, 4.717959ms, 4.5085ms, 5.199833ms, 5.043333ms, 4.712917ms, 4.917084ms, 4.768667ms, 4.796834ms, 5.033834ms, 4.456958ms, 4.660833ms, 4.260875ms, 4.738458ms, 4.844583ms, 4.477917ms, 5.028625ms, 5.171916ms, 4.142792ms, 4.627209ms, 5.301375ms, 4.926125ms, 4.743667ms, 5.094ms]
fresh-root p50=4.921604ms p95=14.502333ms
empty-table samples=[5.579542ms, 5.320166ms, 4.875625ms, 4.902792ms, 4.687833ms, 5.198625ms, 4.861041ms, 4.620875ms, 4.687916ms, 4.930917ms, 4.887708ms, 4.710916ms, 4.607833ms, 4.514458ms, 4.616ms, 5.186292ms, 4.311583ms, 5.234042ms, 4.663417ms, 4.554792ms, 4.549625ms, 4.049458ms, 3.677708ms, 4.608708ms, 4.562041ms, 4.785541ms, 4.868166ms, 5.242375ms, 4.043917ms, 4.161875ms]
empty-table p50=4.687874ms p95=5.320166ms
future-job samples=[5.4795ms, 4.519ms, 4.374875ms, 4.680375ms, 4.909209ms, 5.185792ms, 5.008ms, 4.37225ms, 4.890834ms, 4.540709ms, 4.708041ms, 4.358875ms, 4.310583ms, 4.31575ms, 3.787083ms, 3.814542ms, 3.470083ms, 3.821959ms, 3.258708ms, 3.270791ms, 3.616792ms, 3.951375ms, 3.668292ms, 3.918208ms, 4.396ms, 4.265875ms, 3.988042ms, 4.688ms, 5.056625ms, 5.02ms]
future-job p50=4.365562ms p95=5.185792ms
```

- 通过　`cargo test --workspace --locked --no-fail-fast --test routines_store --test routines_tick --test routines_webhook --test wakeup_tool --test cli_tools_whitelist -- -q`，退出 0。cli_tools_whitelist 4 项、routines_store 9 项、routines_tick 9 项、routines_webhook 8 项、wakeup_tool 4 项，共 34 项。修复前同名场景分别因退出码 1、跟随链接、错误 Killed 回执、跳转未送达、取消超时而失败。
- 失败　第二轮基线 `ae66bbe1d6fd92c097a25cecc806dd45c508d5e3385c6d5169292365a09da721` 执行 `cargo test --workspace --locked --no-fail-fast -- -q`，退出 101。209 个目标中仅 cli_tui 一项断言失败，见 C06。第三轮仅修改该测试脚本与注释，复用第二轮相同生产代码、依赖、编译选项、平台、工具链下的 release 样本和五组定向回归。
- 通过　第三轮 `cargo test --workspace --locked --test cli_tui -- -q` 19/19，`cargo test --locked --all-features --test dependency_graph -- -q` 9/9，均退出 0。
- 通过　最终基线 `cargo test --workspace --locked -- -q` 退出 0。200 个测试目标、9 个文档测试目标，逐目标取最终汇总，2,094 项通过、0 失败、9 忽略。另有 `harness = false` 的 cron_process 和工具库 sandbox_trampoline 正常退出，未计入用例数。忽略项为单独执行的 cron_idle、原生升级子进程与 Windows 专项、两项生成操作和四项在线手测。工作区内 cli_tui 19 项再次通过，cron_templates 本机 plutil 通过。
- 不适用　生产 WebUI、ACP、语音、旧数据兼容和真实外部凭据验证均不在本地验收范围。

## 独立完整评审（2026-12-29 至 2026-12-30）

用户另行授权。以首次评审终点为起点，基于工作区源码、未跟踪文件和锁定的本地 Seek 重新检查上表全部 T1–T8 及 15 组行为。第一轮按 CLI 与子进程、工具与交互、通知三组独立交叉检查，主评复查调度内核和跨组调用。第二轮复核修复后的接口、取消与资源回收、数据隔离、跨平台分支、测试和文档。复查 `d99b86b`、`199127d` 到 `c79b470` 的相关路径，Plan 4 与 Plan 5 仍经进程入口和根宿主协作，无新增反向依赖。

| 编号 | 复现与影响 | 修复与回归 |
| --- | --- | --- |
| M4P6-C07 | T3/T7。错误的 `cron/env` 行原样出现在运行回执和任务历史，合成凭据断言失败。 | `routines/env.rs` 仅报路径、行号、错误种类。routines_env 及 cli_cron 检查两类语法错误、输出与落盘。 |
| M4P6-C08 | T5/T7。无写端的 FIFO 使 env 读取超时，调度与前台共享运行时。 | Unix 非阻塞打开并核实常规文件，保留合法文件链接与缺失语义。routines_env 使用真实 FIFO。 |
| M4P6-C09 | T4。目录对当前用户不可写或任务表不可读，指定唤醒工具仍进入模型调用，两个用例均退出 1。 | `session.rs` 经 Store 和 flock 核实实际权限。无创建、改写或加锁。cli_tools_whitelist 复测退出 2，目录、表和锁不变。 |
| M4P6-C10 | T7。构造后撤回触发文件仍执行一次。若无法删除，后续扫描还可重复执行。 | `routines/{tick,trigger}.rs` 将消费成功作为启动条件。失败时告警并撤销本次临时记录。routines_trigger 复测调度数和记录数均为零。 |
| M4P6-C11 | T2/T3。设置 HTTP_PROXY 且缺 NO_PROXY 时，本机接收端的带令牌 URL 与正文被转给代理。 | `routines/webhook.rs` 将回环排除应用于每跳代理选择，保留环境代理与用户排除项。cli_cron 中真实目标和代理均用回环替身，确认只有目标收到 POST。 |
| M4P6-C12 | T5/T7。Unix 取消后，调度进程已返回，Bash 独立进程组中的测试进程仍保持连接。 | `bgjob/proc_unix.rs`、`routines/tick.rs` 对当前可执行文件启动的子 CLI 先发送 SIGTERM，继续排空管道并最多等待 6 秒，然后强制清理原进程组。cron_process 分别核对取消、超时、连接关闭、单次计账、原因和锁释放。 |
| M4P6-C13 | T2/T4/T6。原测试未直接覆盖飞书两条成功入口、TUI 运行中刷新及无盘零读取、旧调度目录和记录隔离。 | `feishu_bot.rs` 以测试专有回环地址验证 dispatcher 与 probe。TUI contracts 跑真实事件循环，cli_cron_integration 验证旧目录诱饵和无版本数据。 |

**证据边界**　Unix 宽限期针对正常响应信号的子 CLI。强制回收仅能验证原进程组，无法保证任意脱离该组并拒绝协作的程序被回收。Windows 保留 Job Object 路径，待原生 CI。未注册系统服务，未使用真实凭据。

**延后 P2**　飞书返回不超过 300 秒的短期令牌时，按锁定版提前五分钟刷新的策略，排队请求可能逐次刷新。保留该策略。普通 HTTP 首次 4xx 独立断言、桌面超时精确上界断言列为测试增强，已核对实现中的 4xx 分支及 5 秒期限。

### 独立评审验证

- 通过　同一 macOS arm64、Rust/Cargo 1.90.0。重新执行 `cargo fmt --check --all`、`git diff --check`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings`，退出 0。冻结摘要、测试目标及链接复核一致。Cargo.lock、冻结资产和 CI 配置无变化。
- 通过　`cargo test --workspace --locked --no-fail-fast --test cli_tools_whitelist --test cli_cron --test cli_cron_integration --test cron_process --test contracts --test routines_trigger --test routines_tick --test routines_store --test routines_webhook --test routines_env --test wakeup_tool -- -q`，退出 0。66 项标准测试和 cron_process 自定义入口。修复前 C07–C12 各有失败证据，相关 Cargo 命令退出 101。
- 通过　`cargo test --release --locked --test cron_idle -- --ignored --nocapture` 退出 0。实现基线 `85d1edd0a978dc163931655bfd6df3773d855afbdc7514563d93bd0892d1242c`，release 二进制 SHA-256 `168e00f462b27f12f198e658e8b5476b13a48c757d96ed1f916e044bfbfa4536`。2026-12-29 19:05 CST，Apple M4 Pro，12 逻辑核，负载 4.91 / 3.31 / 2.98。三组 90 个样本，最高 p95 为 9.006667 毫秒。首个样本 539.326834 毫秒，未复现前次 880 秒异常，原异常原因仍未确认。

```text
fresh-root samples=[539.326834ms, 9.006667ms, 4.689541ms, 3.586292ms, 4.665625ms, 4.448167ms, 4.11475ms, 3.798125ms, 3.693917ms, 3.855875ms, 4.002959ms, 3.715833ms, 3.5835ms, 3.461833ms, 3.491375ms, 3.213417ms, 3.118834ms, 3.162583ms, 3.074125ms, 2.939542ms, 2.937584ms, 2.8295ms, 2.789792ms, 2.722583ms, 2.788792ms, 2.72675ms, 2.940041ms, 2.725084ms, 2.81325ms, 2.739208ms]
fresh-root p50=3.337625ms p95=9.006667ms
empty-table samples=[2.84675ms, 2.70175ms, 2.616584ms, 2.741791ms, 2.758875ms, 2.571917ms, 2.57875ms, 2.637542ms, 2.629417ms, 2.650625ms, 2.650042ms, 2.622125ms, 2.559709ms, 2.571625ms, 2.664583ms, 2.600292ms, 2.656167ms, 2.668125ms, 2.700458ms, 2.601834ms, 2.599375ms, 2.536708ms, 2.642625ms, 2.659208ms, 2.671666ms, 2.674958ms, 2.560958ms, 2.629083ms, 2.6ms, 2.548667ms]
empty-table p50=2.633479ms p95=2.758875ms
future-job samples=[3.034542ms, 2.703666ms, 3.686417ms, 3.203334ms, 2.966833ms, 2.988041ms, 2.99425ms, 2.973417ms, 3.311875ms, 3.408167ms, 3.351208ms, 3.607459ms, 3.458541ms, 3.543167ms, 3.73025ms, 3.681541ms, 3.699291ms, 4.190333ms, 4.132792ms, 3.883ms, 4.236167ms, 4.141583ms, 4.418875ms, 4.191542ms, 4.610959ms, 4.574042ms, 4.904417ms, 4.870291ms, 4.872959ms, 5.398625ms]
future-job p50=3.692854ms p95=4.904417ms
```

- 通过　最终基线 `cargo test --workspace --locked --no-fail-fast -- -q` 退出 0，200 个测试目标与 9 个文档测试目标。逐目标取最终汇总，2,104 项通过、0 失败、9 忽略，忽略范围与首次评审相同。工具库 67 项含两条飞书入口回归。两个自定义测试程序 cron_process、工具库 sandbox_trampoline 正常退出，未加进标准用例计数。input 启动后长时间无输出，随后 11 项测试全部通过。采样前进程已结束，未确认启动延迟根因。
- 通过　`cargo test --locked --all-features --test dependency_graph -- -q` 退出 0，9/9。独立评审结束时再次核对冻结正文、工作区摘要、HEAD，与上述最终基线一致。

## 评审结论

- **独立完整评审通过**。首次评审 C01–C06 保持关闭。本次 P1 C07–C13 已解决，均已验证。未解决或未验证 P0/P1、未完成改动、待清理项均无。P2 见独立评审记录。
- **集成补记**　实现提交 `3cbb5f9` 的常规及无缓存三平台 CI 均已通过，含 Linux 和 Windows 模板语法检查。详见[归档](../archive/m4-plan6-scheduler-integration/README.md)。PR 检查与合并结果以 GitHub 记录为准。
- **评审时的待验项**　T8 缺少三平台调度器实机证据，按原计划阻塞 M4 完整签收。2026-12-30 归档时改为[逐平台手测 TODO](../deferred.md#m4-收口核对)，保留未实测结论。
