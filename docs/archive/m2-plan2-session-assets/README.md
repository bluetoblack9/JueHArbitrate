# M2.1 Plan 2（`assets`、`session` 单写者存储与 `sessionexport`）交付归档

M2.1 Plan 2 已完成共享原子写与纯 `std` 时间/CSPRNG 原语（`arbitrate-state::atomic`）、项目级内容寻址图片与文档资产库（`arbitrate-state::assets`）、Session v1 单写者持久化与四入口恢复矩阵（`arbitrate-state::session`），以及纯函数确定性 Markdown 会话导出（`arbitrate-surfaces::sessionexport`），并经本地全量门禁与三平台原生 CI 验证通过。

- 实施基线：`71b15cbe9a9af53a3ea159501a485369d1730b78`（PR #11 `docs/index-foundation` 合并提交）
- 冻结实现提交：`a732bf33f15b1ff6d75c4892e9b498579f47e14c`（功能分支 `feat/m2-plan2-session-assets`）
  - `f983461` `feat(state): 新增共享原子写原语与纯 std 时间随机工具`
  - `901f3e2` `feat(state): 实现项目级内容寻址图片与文档资产库`
  - `bc2bfe9` `feat(state): 实现 Session v1 领域模型、磁盘 DTO 与修复分叉逻辑`
  - `b7b7f97` `feat(state): 实现单写者 SessionWriter、四入口恢复矩阵与损坏验收`
  - `e705e87` `feat(surfaces): 实现确定性 sessionexport Markdown 渲染`
  - `bbb288a` `docs(plan): 记录 M2.1 Plan 2 执行计划与行为覆盖表`
  - `a732bf3` `fix(state): 兼容 Windows 强制锁语义并消除测试未用变量告警`
- 执行计划原件与上游行为覆盖记录：[2026-12-03-m2-plan2-session-assets.md](../../superpowers/plans/2026-12-03-m2-plan2-session-assets.md)（含完整「上游测试或设计锚点 → Rust 验收用例 / 已登记偏差」覆盖表，归档目录不重复复制计划快照）
- 同步回写的权威契约文档：[m2-state-schema.md](../../m2-state-schema.md)（§1.2 / §2.5 / §2.6）、[DECISIONS.md](../../DECISIONS.md)（D08）、[plans/m2-headless-agent.md](../../plans/m2-headless-agent.md)（§M2.1 / §3）、[MIGRATION.md](../../MIGRATION.md)（§3）

## 任务与验证对应

| 任务 | 交付 | 验收依据 |
| --- | --- | --- |
| Task 1 | `crates/arbitrate-state/src/atomic.rs`：`ensure_dir_0700`（逐级仅对新建目录设 `0700`）、`set_file_mode_0600`、`write_atomic*`（排他 `.tmp` + `sync_all` + Windows 共享冲突有界重试 + `.tmp` 清理）、纯 `std` 时间工具（含超出 `0000..=9999` 年 `Unix seconds: <secs>` 回退）、`random_bytes_8`（Unix `/dev/urandom`、Windows `BCryptGenRandom`，熵源失败沿错误返回） | `arbitrate-state` 单元测试（`atomic::tests::*`，9 passed） |
| Task 2 | `crates/arbitrate-state/src/assets.rs`：内容寻址 `sha256[:6]+ext` 图片（32 MiB）与文档（100 MiB）资产库、跨 OS 资产名守卫、对已打开普通文件至多 `max + 1` 字节有界读取（拒绝 FIFO/目录等非普通文件）、托管资产条目拒绝跟随符号链接/reparse point（Unix `O_NONBLOCK \| O_NOFOLLOW`，Windows `FILE_FLAG_OPEN_REPARSE_POINT` + reparse 属性校验） | `arbitrate-state` 单元测试（`assets::tests::*`，5 passed）与 [crates/arbitrate-state/tests/assets.rs](../../../crates/arbitrate-state/tests/assets.rs)（11 passed） |
| Task 3 | `crates/arbitrate-state/src/session/{mod,model}.rs`：Session v1 18 字段 `SessionHeader`、磁盘消息/嵌套 DTO（剥离流式 `index` 与 `ImagePart::url`）、闰年严格 32 字符 `validate_id`、`generate_id*`、`Session::repair` / `fork` | `arbitrate-state` 单元测试（`session::model::tests::*`，12 passed） |
| Task 4 | `crates/arbitrate-state/src/session/store.rs`：懒建目录 `Store`、不可变身份单写者 `SessionWriter`（`<id>.lock` 全生命周期独占、按次重开数据文件、`create()` 锁内判重与首行原子发布、分叉预填充先 `save_atomic` 再 `append_message`）、独立 `save_to`/`save_to_at`/`load_from`（`<filename>.lock` 并拒绝 `.lock` 及托管 `<id>.jsonl` 路径/别名）、四入口恢复矩阵、无盘 `--no-save` 三目录快照、跨进程锁争用测试 | `arbitrate-state` 单元测试（`session::store::tests::*`，4 passed）、[session.rs](../../../crates/arbitrate-state/tests/session.rs)（22 passed）、[session_nosave.rs](../../../crates/arbitrate-state/tests/session_nosave.rs)（3 passed）、[corruption.rs](../../../crates/arbitrate-state/tests/corruption.rs)（5 passed） |
| Task 5 | `crates/arbitrate-surfaces/src/sessionexport.rs`：纯函数 `render` / `render_opt`、品牌标题 `# arbitrate session <id>`、时间 RFC 3339 与越界年回退、工具参数排序折叠与 CR/LF 单行转义、`data:` URL 非内联占位、自适应反引号 thinking 围栏、Unicode 安全截断 | [crates/arbitrate-surfaces/tests/sessionexport.rs](../../../crates/arbitrate-surfaces/tests/sessionexport.rs)（11 passed） |

## 本地验收记录

验收环境为 Rust `1.90.0 (1159e78c4 2025-09-14)`、`aarch64-apple-darwin`。

| 验证 | 结果 |
| --- | --- |
| `git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE` | 通过（零差异） |
| `cargo fmt --check --all` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过（0 warnings） |
| `cargo clippy -p arbitrate-state -p arbitrate-surfaces --all-targets --locked -- -D warnings` | 通过（0 warnings） |
| `cargo test -p arbitrate-state -p arbitrate-surfaces --locked -- -q` | 通过：`arbitrate-state` 72 passed（30 unit + 11 `assets` + 1 `contracts` + 5 `corruption` + 22 `session` + 3 `session_nosave`）；`arbitrate-surfaces` 11 passed（11 `sessionexport`）；较 M2.0 基线净增 82 项测试 |
| `cargo test --locked --test dependency_graph -- -q` | 通过（8 passed，`arbitrate-state` 仅依赖 `arbitrate-core` 且零禁止网络/UI 传递依赖） |
| `cargo test --workspace --locked -- -q` | 全部通过，0 failed |

## 三平台原生 CI 签收

- 首轮推送 `bbb288a`（[Run 47101413388](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47101413388)）中 Linux 与 macOS 均一次通过；Windows 检出 `crates/arbitrate-state/tests/session.rs` 中持锁期间直接读锁文件触发 Windows 强制锁错误（OS error 33）及 `#[cfg(unix)]` 外未使用变量告警。
- 修复提交 `a732bf33f15b1ff6d75c4892e9b498579f47e14c` 触发的 Push [Run 47102348722](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47102348722) 三个平台原生 job 全部一次通过：

| Runner | 结论与通过步骤 | Push Job 链接 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`：格式、严格 Clippy、锁定工作区测试、`cargo-deny` 依赖与安全通告审计、`x86_64-unknown-linux-musl` 检查 | [Linux push job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47102348722/job/144239078670) |
| `macos-latest` | `completed / success`：格式、严格 Clippy、锁定工作区测试 | [macOS push job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47102348722/job/144239078577) |
| `windows-latest` | `completed / success`：原生构建与链接、格式、严格 Clippy、锁定工作区测试 | [Windows push job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47102348722/job/144239078326) |

> **Windows 资产链接实测登记**：核查 `windows-latest` job `144239078326` 日志，runner 具备符号链接创建权限并**实际创建了真实符号链接**，完整通过两项托管链接拒绝集成测试（`managed_asset_load_and_dedup_reject_links` 与 `managed_open_rejects_link_replaced_after_precheck`），同时通过打开选项与 reparse 元数据单测 `assets::tests::managed_windows_open_uses_reparse_point_flag_and_rejects_reparse_metadata`（该单测亦在权限受限、无法创建符号链接的 Windows 本地环境中独立守卫 `FILE_FLAG_OPEN_REPARSE_POINT` 与 `FILE_ATTRIBUTE_REPARSE_POINT` 校验逻辑）。
>
> **跨平台门禁口径**：本机 macOS 未安装 `cargo-deny` 与 `x86_64-unknown-linux-musl` 目标，这两项门禁以 `ubuntu-latest` 原生 runner 实际结果为准；Windows 原生构建与含 `#[cfg(windows)]` 用例在内的测试以 `windows-latest` 原生 runner 实际结果为准。
