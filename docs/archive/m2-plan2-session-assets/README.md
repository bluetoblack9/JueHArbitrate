# M2.1 Plan 2（`assets`、`session` 单写者存储与 `sessionexport`）交付归档

M2.1 Plan 2 已完成共享原子写与纯 `std` 时间/CSPRNG 原语（`arbitrate-state::atomic`）、项目级内容寻址图片与文档资产库（`arbitrate-state::assets`）、Session v1 单写者持久化与四入口恢复矩阵（`arbitrate-state::session`），以及纯函数确定性 Markdown 会话导出（`arbitrate-surfaces::sessionexport`），并经本地全量门禁与三平台原生 CI 验证通过。

- 实施基线：`71b15cbe9a9af53a3ea159501a485369d1730b78`（PR #11 `docs/index-foundation` 合并提交）
- 冻结实现提交为 `1abbd12c1562fb1751b8a1e3933bd9a0feda34bc`，位于 `feat/m2-plan2-session-assets`。
  - `f983461` `feat(state): 新增共享原子写原语与纯 std 时间随机工具`
  - `901f3e2` `feat(state): 实现项目级内容寻址图片与文档资产库`
  - `bc2bfe9` `feat(state): 实现 Session v1 领域模型、磁盘 DTO 与修复分叉逻辑`
  - `b7b7f97` `feat(state): 实现单写者 SessionWriter、四入口恢复矩阵与损坏验收`
  - `e705e87` `feat(surfaces): 实现确定性 sessionexport Markdown 渲染`
  - `bbb288a` `docs(plan): 记录 M2.1 Plan 2 执行计划与行为覆盖表`
  - `a732bf3` `fix(state): 兼容 Windows 强制锁语义并消除测试未用变量告警`
  - `18c38aa` `fix(core): 重试 Windows 配置文件的临时共享冲突`
  - `1abbd12` `fix(state): 修正会话锁释放与 JSONL 尾段恢复`
- 执行计划原件与上游行为覆盖记录：[2026-12-03-m2-plan2-session-assets.md](../../superpowers/plans/2026-12-03-m2-plan2-session-assets.md)（含完整「上游测试或设计锚点 → Rust 验收用例 / 已登记偏差」覆盖表，归档目录不重复复制计划快照）
- 同步回写的权威契约文档：[m2-state-schema.md](../../m2-state-schema.md)（§1.2 / §2.5 / §2.6）、[DECISIONS.md](../../DECISIONS.md)（D08）、[plans/m2-headless-agent.md](../../plans/m2-headless-agent.md)（§M2.1 / §3）、[MIGRATION.md](../../MIGRATION.md)（§3）

## 任务与验证对应

| 任务 | 交付 | 验收依据 |
| --- | --- | --- |
| Task 1 | `crates/arbitrate-state/src/atomic.rs`：`ensure_dir_0700`（逐级仅对新建目录设 `0700`）、`set_file_mode_0600`、`write_atomic*`（排他 `.tmp` + `sync_all` + Windows 共享冲突有界重试 + `.tmp` 清理）、纯 `std` 时间工具（含超出 `0000..=9999` 年 `Unix seconds: <secs>` 回退）、`random_bytes_8`（Unix `/dev/urandom`、Windows `BCryptGenRandom`，熵源失败沿错误返回） | `arbitrate-state` 单元测试（`atomic::tests::*`，9 passed） |
| Task 2 | `crates/arbitrate-state/src/assets.rs`：内容寻址 `sha256[:6]+ext` 图片（32 MiB）与文档（100 MiB）资产库、跨 OS 资产名守卫、对已打开普通文件至多 `max + 1` 字节有界读取（拒绝 FIFO/目录等非普通文件）、托管资产条目拒绝跟随符号链接/reparse point（Unix `O_NONBLOCK \| O_NOFOLLOW`，Windows `FILE_FLAG_OPEN_REPARSE_POINT` + reparse 属性校验） | `arbitrate-state` 单元测试（`assets::tests::*`，5 passed）与 [crates/arbitrate-state/tests/assets.rs](../../../crates/arbitrate-state/tests/assets.rs)（11 passed） |
| Task 3 | `crates/arbitrate-state/src/session/{mod,model}.rs`：Session v1 18 字段 `SessionHeader`、磁盘消息/嵌套 DTO（剥离流式 `index` 与 `ImagePart::url`）、闰年严格 32 字符 `validate_id`、`generate_id*`、`Session::repair` / `fork` | `arbitrate-state` 单元测试（`session::model::tests::*`，12 passed） |
| Task 4 | `Store` 与持 `<id>.lock` 的 `SessionWriter`、独立 transcript 保存、四入口恢复矩阵、无盘读取与跨进程锁争用。复评补齐锁守卫显式解锁、硬链接拒绝、合法无 LF 尾记录及非法 UTF-8 边界。 | `arbitrate-state` store 单元测试（5 passed）、[session.rs](../../../crates/arbitrate-state/tests/session.rs)（23 passed）、[session_nosave.rs](../../../crates/arbitrate-state/tests/session_nosave.rs)（3 passed）、[corruption.rs](../../../crates/arbitrate-state/tests/corruption.rs)（6 passed） |
| Task 5 | `crates/arbitrate-surfaces/src/sessionexport.rs`：纯函数 `render` / `render_opt`、品牌标题 `# arbitrate session <id>`、时间 RFC 3339 与越界年回退、工具参数排序折叠与 CR/LF 单行转义、`data:` URL 非内联占位、自适应反引号 thinking 围栏、Unicode 安全截断 | [crates/arbitrate-surfaces/tests/sessionexport.rs](../../../crates/arbitrate-surfaces/tests/sessionexport.rs)（11 passed） |

## 本地验收记录

验收环境为 Rust `1.90.0 (1159e78c4 2025-09-14)`、`aarch64-apple-darwin`。

| 验证 | 结果 |
| --- | --- |
| `git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE` | 通过（零差异） |
| `cargo fmt --check --all` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过（0 warnings） |
| `cargo clippy -p arbitrate-state -p arbitrate-surfaces --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo test -p arbitrate-state -p arbitrate-surfaces --locked -- -q` | `arbitrate-state` 75 项通过，`arbitrate-surfaces` 11 项通过 |
| `cargo test --locked --test dependency_graph -- -q` | 通过（8 passed，`arbitrate-state` 仅依赖 `arbitrate-core` 且零禁止网络/UI 传递依赖） |
| `cargo test --workspace --locked --no-fail-fast -- -q` | 591 项通过，0 失败，5 项按配置忽略 |

## 三平台原生 CI 签收

- 首轮推送 `bbb288a`（[Run 47101413388](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47101413388)）中 Linux 与 macOS 均一次通过；Windows 检出 `crates/arbitrate-state/tests/session.rs` 中持锁期间直接读锁文件触发 Windows 强制锁错误（OS error 33）及 `#[cfg(unix)]` 外未使用变量告警。
- 修复提交 `a732bf3` 的 Push 三平台通过。随后 `0fd7541` 的 PR 检查中，Windows `concurrent_saves_never_expose_partial_config` 因读取配置时出现 Win32 错误码 `5` 失败。 [前次 Push](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47102348722) · [PR 失败记录](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47103926311/job/144244553934)
- `18c38aa` 修复 Windows 配置读写对临时共享错误的处理，`1abbd12` 修复会话锁释放及 JSONL 恢复契约。冻结 SHA `1abbd12` 对应的 Push 三平台原生任务全部通过。 [Run 47128287984](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47128287984)

| Runner | 结论与通过步骤 | Push Job 链接 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`，含锁定工作区测试、`cargo-deny` 审计和 `x86_64-unknown-linux-musl` 检查 | [Linux push job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47128287984/job/144330650500) |
| `macos-latest` | `completed / success`，含格式、严格 Clippy 和锁定工作区测试 | [macOS push job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47128287984/job/144330650504) |
| `windows-latest` | `completed / success`，含原生构建与链接、格式、严格 Clippy 和锁定工作区测试 | [Windows push job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47128287984/job/144330650239) |

> 本轮 Windows 日志确认 `concurrent_saves_never_expose_partial_config`、`save_to_rejects_hard_link_to_managed_session` 和 `matrix_invalid_utf8_uncommitted_tail_four_entries` 均通过。两项托管资产链接拒绝用例实际创建了符号链接并通过。 [本轮 Windows 实测](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47128287984/job/144330650239)
>
> **跨平台门禁口径**：本机 macOS 未安装 `cargo-deny` 与 `x86_64-unknown-linux-musl` 目标，这两项门禁以 `ubuntu-latest` 原生 runner 实际结果为准；Windows 原生构建与含 `#[cfg(windows)]` 用例在内的测试以 `windows-latest` 原生 runner 实际结果为准。
