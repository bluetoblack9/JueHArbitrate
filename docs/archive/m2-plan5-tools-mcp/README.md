# M2.2（下）Plan 5 交付归档

本批交付 24 个内置工具、会话工具集组装和冻结、MCP 双来源配置与授权、stdio JSON-RPC 客户端与动态工具桥。上游按本机覆盖文件 `UPSTREAM-REFERENCE.local.txt` 指向的 Seek 源码静态核对，锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`。

- 实施基线为 `efbdf41765053f5a2f142359ffc46e2fb010e621`，评审修复后的实现提交为 `ffb61789c0a86e75f89f95bea70da0cb6e14b132`。
- [代码评审记录](../../reviews/m2-plan5-tools-mcp-code-review.md)包含本轮修复、回归用例和剩余风险。
- [Plan 5 执行计划](../../superpowers/plans/2026-12-10-m2-plan5-tools-mcp.md) · [实际行为覆盖](../../superpowers/plans/2026-12-10-m2-plan5-tools-mcp.md#plan-5-实施覆盖) · [M2 测试矩阵](../../m2-test-matrix.md)

## 本机验证

在 macOS arm64、Rust 1.90.0 下执行。

| 门禁 | 结果 |
| --- | --- |
| `cargo fmt --check --all` 与 `git diff --check` | 通过 |
| 工作区严格 Clippy 与 `arbitrate-tools --all-targets` 严格 Clippy | 通过 |
| `cargo test --workspace --locked -- -q` | 1072 项 libtest 结果通过（含子进程验证），5 项按配置忽略，另 `sandbox_trampoline` 通过 |
| 全特性依赖图与 M2.0 契约测试 | 分别通过 8 项与 1 项 |
| 冻结资产、M2.0 契约源码与 Schema §6/§8 | 与基线逐字节一致 |
| Windows 交叉检查 | 本机仅安装 macOS arm64 目标。Windows 构建和测试由下表的原生 runner 验证。 |

此前本机全量验证 `006f4cc` 时，`foreground_head_tail_preservation_65k_overlap_and_128k_burst` 在 `tests/bgjob.rs:235` 出现前台快照头部 0 字节、预期 8192 字节，所在测试二进制结果为 9 通过、1 失败。该用例单独复跑和随后全量复跑均通过。额外并发复跑时，另一用例 `four_concurrent_process_jobs_have_independent_pipe_eof` 的一个子进程在清理前已收到 `SIGKILL`，两条管道正常读到 EOF。信号来源尚未确认。

## 三平台原生 CI

实现提交 `ffb61789c0a86e75f89f95bea70da0cb6e14b132` 的 Push CI `48989047028` 和 PR #16 CI `48989052198` 均通过。下表列出 Push CI 的原生任务。

| Runner | 原生 Job | 结果 |
| --- | --- | --- |
| `ubuntu-latest` | `150679089150` | 通过格式、严格 Clippy、工作区锁定测试、`cargo-deny` 和 musl 检查 |
| `macos-latest` | `150679089139` | 通过格式、严格 Clippy 和工作区锁定测试 |
| `windows-latest` | `150679088862` | 通过 Windows 原生构建、格式、严格 Clippy 和工作区锁定测试 |

## 接入边界

Plan 6 接入 Agent 回调、取消收尾、持久信任库与系统提示。Plan 7 接入真实 CLI 的信任交互、工具白名单和会话恢复。[M2 阶段契约](../../plans/m2-headless-agent.md)

组装验证覆盖发现中断回收、未知白名单的原子校验及真实 stdio 关停。`tests/mcp_client_stdio.rs` 通过 Rust `mcp-mock` 记录的 PID 核对了白名单拒绝后进程已回收，并验证关闭一个会话后另一个会话仍能派发请求。
