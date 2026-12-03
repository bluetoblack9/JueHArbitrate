# M2.0 前置契约、Schema 规范与测试底座（M2 Plan 1）交付归档

M2.0（M2 Plan 1）已完成 M0/M1 接口兼容补丁、`arbitrate-state` / `arbitrate-tools` 跨层解耦契约、M2 纯 Rust 外部依赖锁定与外部传递依赖黑名单门禁、测试底座与 `mcp-mock` 扩展，以及 M2 持久化 Schema / 单写者提交边界 / 测试矩阵规范文档，并经本地全量门禁与三平台原生 CI 验证通过，解除 M2.1（批 A）阻塞。

- 实施基线：`a9cb9060bb3a873d669cb788add748f963fbeb79`（PR #9 M1.4 合并提交）
- M2.0 冻结实现提交：`a5104741e498fe42f12ed731c18934013d9f1db0`（功能分支 `feat/m2-foundation-contracts`）
  - `9a69ce7` `feat(core): 新增项目级 MCP 路径与物理根规范化辅助`
  - `a1c4710` `feat(providers): 新增 OwnedFileResolver 并支持 OpenAiProvider 无密钥本地端点`
  - `3cb43b6` `feat(m2): 固化 state 与 tools 跨层解耦接口与工具 DTO`
  - `3c0a7dd` `chore(deps): 锁定 M2 纯 Rust 依赖并扩展传递外部依赖黑名单门禁`
  - `1c9cc74` `test(support): 扩展目录快照、脚本化命令替身与 mcp-mock 按工具名分发`
  - `7a2300d` `docs(m2): 定稿 M2 持久化 Schema、单写者提交边界与测试矩阵`
  - `a510474` `chore(deps): 升级 zip 至 9.9.0 以修复 RustSec 安全通告`
- M2.0 PR 与合并提交：PR 待创建（合并后可按既定流程补记最终 PR 编号与合并提交 SHA）
- 计划全文快照：[2026-12-03-m2-plan1-foundation-contracts.md](2026-12-03-m2-plan1-foundation-contracts.md)
- 持久化 Schema 与单写者提交规范：[docs/m2-state-schema.md](../../m2-state-schema.md)
- M2 测试矩阵与事件/CLI 投影规范：[docs/m2-test-matrix.md](../../m2-test-matrix.md)

## M2.0 任务与验证对应

| 任务 | 交付 | 验收依据 |
| --- | --- | --- |
| Task 1 | `arbitrate_core::paths` 新增 `project_mcp_json`、`normalize_canonical_path`、`canonical_project_root` | [crates/arbitrate-core/tests/paths.rs](../../../crates/arbitrate-core/tests/paths.rs)（12 passed，含 Unix symlink 与 Windows verbatim 前缀剥离） |
| Task 2 | `arbitrate_deepseek` 新增 `OwnedFileResolver` / `resolve_files_owned`（`Send + Sync + 'static`）；`arbitrate_llm::OpenAiProvider` 支持空 `api_key` 省略 `Authorization` 头 | [crates/arbitrate-deepseek/tests/resolve.rs](../../../crates/arbitrate-deepseek/tests/resolve.rs)（10 passed）、[crates/arbitrate-llm/tests/compatible.rs](../../../crates/arbitrate-llm/tests/compatible.rs)（3 passed） |
| Task 3 | `arbitrate-state` 固化 `checkpoint::{ChangeKind, ActionSummary}`、`skillmgr::{TarballFetcher, GitFetcher, ...}`；`arbitrate-tools` 固化 `spawner::AgentSpawner`、`callbacks::{ToolSpec, ApprovalCallback, AskUserCallback, Snapshotter, CostSink}` | [crates/arbitrate-state/tests/contracts.rs](../../../crates/arbitrate-state/tests/contracts.rs)（1 passed）、[crates/arbitrate-tools/tests/contracts.rs](../../../crates/arbitrate-tools/tests/contracts.rs)（1 passed） |
| Task 4 | 锁定 M2 纯 Rust 依赖（`regex`、`base64`、`flate2` `rust_backend`、`tar`、`zip 9.9.0` 纯 Rust `deflate`、Linux-only `landlock`、`tokio` 进程/信号/IO/FS 特性；零 C 归档依赖，无 `chrono`/`time`），扩展 `tests/dependency_graph.rs` 检查 `resolve.nodes` 外部传递闭包（默认 + `--all-features`）与 `serde_json/preserve_order` 禁令 | [tests/dependency_graph.rs](../../../tests/dependency_graph.rs)（8 passed）、Linux CI `cargo deny --workspace --locked check` 通过 |
| Task 5 | `tests/support/mod.rs` 新增 `project_canonical`、`seek_home_uncreated_env`、`seek_sessions_dir_uncreated_env`、`seek_sessions_dir_env`、`FsEntry`/`snapshot_tree`（区分 `None` 缺失与 `Some({})` 空根）、`ScriptedRunner`；`src/bin/mcp-mock.rs` 支持 `match_tool`、空行跳过与坏 JSON `-32700` 恢复 | [tests/support_selftest.rs](../../../tests/support_selftest.rs)（5 passed）、[tests/mcp_mock_selftest.rs](../../../tests/mcp_mock_selftest.rs)（6 passed） |
| Task 6 | 定稿 `docs/m2-state-schema.md` 与 `docs/m2-test-matrix.md`，完成全量本地门禁、三平台原生 CI 验证与归档 | [docs/m2-state-schema.md](../../m2-state-schema.md)、[docs/m2-test-matrix.md](../../m2-test-matrix.md)、[Run 47028939551](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47028939551) |

## 本地验收记录

验收环境为 Rust `1.90.0 (1159e78c4 2025-09-14)`、`aarch64-apple-darwin`。

| 验证 | 结果 |
| --- | --- |
| `git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE` | 通过（零差异） |
| `rg '^name = "(libz-sys\|bzip2-sys\|zstd-sys\|openssl-sys)"' Cargo.lock` | 通过（无匹配，零 C 压缩/OpenSSL sys crate） |
| `cargo fmt --check --all` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-core --lib --test paths --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-deepseek -p arbitrate-llm -p arbitrate-state -p arbitrate-tools --all-targets --locked -- -D warnings` | 通过 |
| `cargo clippy --test dependency_graph --test support_selftest --test mcp_mock_selftest --locked -- -D warnings` | 通过 |
| `cargo build --workspace --locked` | 通过 |
| `cargo test --workspace --locked` | 75 套件共 502 passed，0 failed，5 ignored（既有 488 项 + 本批新增 14 项；原有 5 个 ignored 维持不变） |

## 三平台原生 CI 签收

- 首轮推送 `7a2300ddaf4d51a55b1eb5c36c072e81cc2ce6d7`（[Run 47027653074](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47027653074)）中，macOS 与 Windows 原生 job 一次通过，Ubuntu `cargo-deny` 审计检出 `zip 2.6.1` 存在 6 条 RustSec 安全通告（`RUSTSEC-2026-0367/0368/0369/0429/0545/0548`，均已在 `zip >= 9.0.5` 修复）。
- 随即将根 `Cargo.toml` 的 `zip` 升级锁定至纯 Rust `zip 9.9.0`（`default-features = false, features = ["deflate"]`，提交 `a5104741e498fe42f12ed731c18934013d9f1db0`），触发的 [Run 47028939551](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47028939551) 三个平台原生任务全部一次通过：

| Runner | 结论与通过步骤 | Job 链接 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`：格式、严格 Clippy、锁定工作区测试、`cargo-deny` 依赖与安全通告审计、`x86_64-unknown-linux-musl` 检查 | [Linux job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47028939551/job/143988718878) |
| `macos-latest` | `completed / success`：格式、严格 Clippy、锁定工作区测试 | [macOS job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47028939551/job/143988718422) |
| `windows-latest` | `completed / success`：原生构建与链接、格式、严格 Clippy、锁定工作区测试 | [Windows job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47028939551/job/143988718836) |

> 说明：本机 macOS 未安装 `cargo-deny` 与 `x86_64-unknown-linux-musl` 目标，这两项门禁以 `ubuntu-latest` 原生 runner 的实际通过结果为准；Windows 原生构建与测试以 `windows-latest` 原生 runner 的实际通过结果为准。
