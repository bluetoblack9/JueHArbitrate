# M5 Plan 1 前置契约、依赖与底座准备代码评审

# Code Review Status

- **状态**：已通过（本地代码评审通过；实现提交 `ce557c5` 三平台原生 CI Run `52723028726` 全部通过，已归档待合并）
- **目标计划及冻结基线**：[执行计划](../superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md)正文第 1–143 行（含第 143 行末 LF，排除 `## Review Status` 及前置空行；复算时将勾选框还原为未勾选、§3 最后一列还原为“待实施”），SHA-256 为 `64c7447cf95972f5e18cfc2b313332ca9c4abb79d751dcee00df9227c8f21df5`（本次评审未修改冻结计划正文及计划评审状态）。[M5 阶段拆分](../plans/m5-surfaces.md)（冻结基线 `6cdea3d55e424382bced89a32a15625050d1789cfd3276aafcecd1502799c7d2`）已核对。
- **实施前基线及当前代码基线**：实施前基线为 `5eb8552`（分支 `feat/m5-plan1-foundation-contracts`，基于原 `docs/m5-m6-plans` 并继承 `main @ a0e6649`）；当前最终验收基线为 `5eb8552` + 工作区全部 19 个变更/新增文件（`Cargo.toml`、`Cargo.lock`、`crates/arbitrate-core/src/paths.rs`、`crates/arbitrate-core/tests/paths.rs`、`crates/arbitrate-surfaces/Cargo.toml`、`crates/arbitrate-surfaces/src/lib.rs`、`crates/arbitrate-surfaces/src/rpc/{mod,types,registry}.rs`、`crates/arbitrate-surfaces/src/controlplane/{mod,frontend}.rs`、`crates/arbitrate-surfaces/tests/contracts.rs`、`src/cli/{mod,subcommands/mod}.rs`、`tests/{cli_scaffold,dependency_graph}.rs`、`docs/{MIGRATION,m2-state-schema,plans/m5-surfaces}.md`，不含执行计划与本评审记录自身），按下方命令复算的内容校验摘要为 `2a8a4f27a0d6cb0e3a289ecf015c2e04f27131ee8106973785df529d674419e9`。
- **本次阶段**：独立全量复评
- **轮次**：正式完整评审 2/3、独立全量复评 2/3（复评起点为正式评审通过基线 `2a8a4f27...`，由未参与首评的独立只读复核者按 `code-review.md` §3.2 先独立审计全部 19 个文件与上游/契约，再与正式评审记录交叉核对，两轮均检出 0 P0 / 0 P1，新增确认 1 项非阻塞 P2 `IR-P2-2`）。
- **完整评审覆盖及复核**：已完成（正式评审 2 轮与未参与首评的独立全量复评 2 轮均覆盖全部 5 维度、§4 风险检查项、跨平台边界与执行证据）。
- **任务与验收覆盖**：见[计划 §3](../superpowers/plans/2026-12-30-m5-plan1-foundation-contracts.md#3-行为覆盖记录)全部 6 组行为覆盖映射，完整覆盖 T1–T6。本地 Seek 锁定提交为 `cb27b90d2979f5f840526100b28ade586d034df9`，静态核对 `internal/rpc/registry.go`、`internal/controlplane/{frontend,executor,bindings,speaker,webfrontend*,voicefrontend,buildtags_test}.go`、`cmd/seek/main.go` 及 `internal/{keyscli,servecli}/*.go`。Plan 2–8、M6 与 M6 后协议演进及 M3/M4 延后手测边界均按计划 §1 保持原状。
- **重写边界**：仅使用 Rust `1.90.0`（edition 2024），零 Go 源码/模块/工具链/运行时/测试依赖；`Cargo.lock` 仅新增纯 Rust `httpdate v1.0.4`（`MIT OR Apache-2.0`，符合 `deny.toml`），无 `h2`、无 C-sys、无 `serde_json/preserve_order`；`arbitrate-surfaces` ↔ `arbitrate-tui` 双向隔离且默认构建不启用 `feishu`；冻结 `assets/{webfrontend.html,LICENSE,NOTICE}` 字节零改动；严守 `~/.arbitrate` 与 `.arbitrate`，无 `~/.seek`/`.seek` 回退。
- **已解决 P0/P1**：无。
- **未解决 P0/P1**：无。
- **延后 P2**：
  - `R1-P2-1` / `IR-P2-1`（`tests/dependency_graph.rs:522-563`）：当前已验证 `arbitrate-surfaces` 显式声明 `"feishu"`、默认构建不启用 `"feishu"`、且默认与 `--all-features` 均无 `"h2"` / C-sys / `preserve_order`；`feishu = []` 当前无依赖，显式断言 `features["feishu"]` 零外部聊天 SDK 闭包留待 Plan 7 落地 `controlplane::feishu` 时一并补齐。
  - `IR-P2-2`（`tests/cli_scaffold.rs:260-267`）：`-benchmark=sample autopilot` 优先级用例当前使用 `.env_clear()`（在 `unattended::Request::validate` 即退出，不触及子进程或网络，跨平台安全）；后续 Plan 4/7 改动 `tests/cli_scaffold.rs` 时可顺手切换为 `support::isolated_command` 以与其他无人值守 CLI 测试保持风格一致。
- **本次未完成改动与清理情况**：无未完成改动，无残留临时文件。
- **验证结果**：在 macOS arm64、Rust `1.90.0 (1159e78c4 2025-09-14)` 上针对最终基线 `2a8a4f27a0d6cb0e3a289ecf015c2e04f27131ee8106973785df529d674419e9` 完整执行并复用（开发验证、正式评审与独立复评输入完全一致）：
  - `cargo fmt --check --all`、`git diff --check`：通过（退出 0）。
  - `cargo clippy --workspace --locked -- -D warnings`：通过（退出 0，0 告警）。
  - `cargo test -p arbitrate-surfaces --locked --all-features -- -q`：通过（18/18，`contracts` 7/7 + `sessionexport` 11/11 + 0 doctests）。
  - `cargo test --workspace --locked -- -q`（按 Plan 1 §4 T7 升级要求）：一次完整通过（退出 0，208 目标 **2,116 passed; 0 failed; 9 ignored**，含 `dependency_graph` 10/10、`paths` 14/14、`cli_scaffold` 11/11、`cli_pathprompt` 8/8、`cli_contract` 9/9、`assets` 5/5、`arbitrate --lib` 92 passed / 2 ignored；另有 `harness = false` 的 `cron_process` 与 `sandbox_trampoline` 正常退出）。（注：全工作区运行壁钟 4h12m9s 含本机休眠与重链测试二进制首次 macOS 系统校验，全程持续推进且零失败。）
- **结论**：
  - 正式评审：**通过**（2/3 轮，0 P0 / 0 P1）。
  - 独立全量复评：**通过**（2/3 轮，0 P0 / 0 P1）。
  - 本地代码评审总结果：**通过**。
  - 三平台原生 CI：**通过**（实现提交 `ce557c5378f4eb1174d43e301a4a4c0f31680fa8`，GitHub Actions Run `52723028726`：Linux `163201186249`、macOS `163201184075`、Windows `163201268466` 全绿；归档见 [archive/m5-plan1-foundation-contracts/README.md](../archive/m5-plan1-foundation-contracts/README.md)）。
  - PR 合并与阶段签收：已更新 `docs/MIGRATION.md` §3.4 与归档 README，待 PR 检查通过后以 merge commit 合并至 `main` 并清理本地分支。
  - 手测状态：本计划无新增手测项（浏览器与 Zed 手测归 M5 Plan 8，M3/M4 延后手测继续按 `docs/deferred.md` 跟踪）。

```sh
{ git diff --name-only 5eb8552 -- Cargo.toml Cargo.lock crates src tests docs/plans docs/DECISIONS.md docs/m2-state-schema.md docs/MIGRATION.md; git ls-files --others --exclude-standard -- crates src tests; } | LC_ALL=C sort -u | xargs shasum -a 256 | shasum -a 256
```
