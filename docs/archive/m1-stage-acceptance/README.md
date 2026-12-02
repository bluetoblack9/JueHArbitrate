# M1 阶段验收（M1.4）交付归档

M1（Provider 层：`arbitrate-deepseek` + `arbitrate-llm` + `opencatalog`）全部批次（M1.0–M1.4）已完成实现、本地全量门禁与三平台原生 CI 验证。

- 实施基线：`bef97c72aec2da6f07547eebeed37a4ee5899f11`（PR #8 合并提交）
- M1.4 冻结实现提交：`d9b5066560a5da520653d103affd765f7315ca6a`（功能分支 `feat/m1-stage-acceptance`）
  - `beab795` `fix(test): 修复回环 SSE 写端断连时的通知竞争`
  - `9c89664` `test(deepseek): 补充工具端点响应头与正文超时回归`
  - `defcd10` `test(providers): 补充跨 provider 请求序列化确定性回归`
  - `d9b5066` `test(providers): 添加手动双门控在线冒烟测试入口`
- M1.4 PR 与合并提交：PR 待创建（合并后在仓库内补记最终 PR 编号与合并提交 SHA）
- 计划全文快照：[2026-12-02-m1-plan9-stage-acceptance.md](2026-12-02-m1-plan9-stage-acceptance.md)
- 全阶段契约与偏差总表：[M1 Provider 契约与验收](../../m1-provider-contract.md#m14-阶段验收与签收)
- 延后与移交清单：[延后登记（M1.4 末）](../../deferred.md#延后登记m14-末)

## M1.4 任务与验证对应

| 任务 | 交付 | 验收依据 |
| --- | --- | --- |
| Task 1 | 修复 `mock_http::SseUntilDisconnect` 写端断连竞争并补充红绿灯回环自测 | [mock_http_selftest.rs](../../../tests/mock_http_selftest.rs)（7 项）与 `anthropic`/`openai`/`gemini`/`stream`/`tts` 回归 |
| Task 2 | 补齐 DeepSeek 工具端点（FIM / Search / ASR / TTS）响应头与正文超时回归（含 ASR 双次 multipart 校验） | [tool_timeouts.rs](../../../crates/arbitrate-deepseek/tests/tool_timeouts.rs)（3 项） |
| Task 3 | 补齐跨 Provider 固定黄金字节请求序列化确定性与 `x-opencode-session` 两态回归 | [deepseek/wire_determinism.rs](../../../crates/arbitrate-deepseek/tests/wire_determinism.rs)（2 项）、[llm/wire_determinism.rs](../../../crates/arbitrate-llm/tests/wire_determinism.rs)（1 项） |
| Task 4 | 新增 `#[ignore]` 双门控（精确 `SEEK_SMOKE="1"` + API key）脱敏手动在线冒烟入口与离线回归 | [smoke_manual.rs](../../../crates/arbitrate-deepseek/tests/smoke_manual.rs)（2 passed / 2 ignored）、[opencode_smoke_manual.rs](../../../crates/arbitrate-llm/tests/opencode_smoke_manual.rs)（1 passed / 1 ignored） |
| Task 5 | 冻结实现 SHA、本地全量门禁与 `--release` UA 复验、三平台原生 CI、契约/偏差总表与归档 | 本归档、[m1-provider-contract.md](../../m1-provider-contract.md) 与 [Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298) |

## 本地验收记录

验收环境为 Rust `1.90.0 (1159e78c4 2025-09-14)`、`aarch64-apple-darwin`。

| 验证 | 结果 |
| --- | --- |
| `git diff --exit-code bef97c7 d9b5066 -- Cargo.lock assets ':(glob)**/Cargo.toml' crates/arbitrate-core` | 通过（零差异） |
| `cargo fmt --check --all` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings` | 通过 |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 73 套件共 488 passed，0 failed，5 ignored（2 个显式 fixture/Han 生成器 + 3 个手动双门控在线冒烟） |
| `cargo test -p arbitrate-llm --release --locked --test http_fixture --test opencatalog_fetch` | 13 passed，0 failed（验证 `--release` UA `arbitrate/0.1.0`） |

## 三平台原生 CI 签收

2026-12-02，推送冻结提交 `d9b5066560a5da520653d103affd765f7315ca6a` 触发的 [Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298) 三个平台原生任务全部一次通过：

| Runner | 结论与通过步骤 | Job 链接 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`：格式、严格 Clippy、锁定工作区测试、`cargo-deny` 依赖审计、`x86_64-unknown-linux-musl` 检查 | [Linux job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145787) |
| `macos-latest` | `completed / success`：格式、严格 Clippy、锁定工作区测试 | [macOS job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145923) |
| `windows-latest` | `completed / success`：原生构建与链接、格式、严格 Clippy、锁定工作区测试 | [Windows job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145408) |

## 手工在线门控状态（8 项）

本轮无真实外部 API 凭据注入，全部 8 项手工门控（DeepSeek Chat / ChatStream / Files / TTS / ASR 与 OpenCode 目录连通 / 聊天用量 / 网关计费资格）均显式登记为 **未运行（未验证）**，详细证据口径与后续归属见 [M1 Provider 契约与验收](../../m1-provider-contract.md#手工在线门控分项状态8-项)。
