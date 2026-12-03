# AGENTS.md

本文件适用于 `arbitrate-rs/`。如有子目录的 `AGENTS.md`，同时遵守该目录的具体约定。

## 项目边界

- `arbitrate` 是产品入口，`mcp-mock` 供测试使用。使用 `rust-toolchain.toml` 固定的 Rust 工具链和 workspace 的 edition。构建、测试和 Clippy 命令使用 `--locked`。
- 上游 Go 代码仅供静态参考，参照提交见 [UPSTREAM-REFERENCE.txt](UPSTREAM-REFERENCE.txt)。验证使用 Rust 测试与自有 fixture。测试期望值从规格推导。项目不兼容旧 Go 项目文件和记录，数据目录使用 `~/.arbitrate` 与 `.arbitrate`。
- 按 crate 职责放置实现。新增或调整依赖前查看 [依赖图测试](tests/dependency_graph.rs)。保留 `core` 的无网络、无 UI 边界。
- 保持冻结的 `assets/webfrontend.html`、`assets/LICENSE` 和 `assets/NOTICE` 的原始字节。品牌适配按计划限定范围，保留协议标识和 `SEEK_*` 环境变量名。
- 先核对任务所属阶段，按职责查阅对应文档（**索引文档仅作导航与红线备忘，绝不替代对应上游 Go 源码及 `*_test.go` 的行为核对**）：
  - **按需索引**：[架构地图](docs/ARCHITECTURE.md)、[关键技术决策](docs/DECISIONS.md)、[迁移进度与映射](docs/MIGRATION.md)（总纲与各阶段子规划见 [docs/seek-rust-rewrite-plan.md](docs/seek-rust-rewrite-plan.md) 与 [docs/plans/](docs/plans/)）。
  - **专项契约与上游核对**：CLI 契约见 [CLI 源码审计](docs/cli-source-audit.md)，存储 Schema 见 [M2 Schema 规范](docs/m2-state-schema.md)，测试矩阵见 [M2 测试矩阵](docs/m2-test-matrix.md)，延后边界见 [延后登记](docs/deferred.md)。实施具体子计划时**从映射路径起读**，遇到跨包调用、配置解析、同包测试、fixture 或上游 `docs/prd/` 设计文档时按引用延伸核对（不漫无目的地重扫无关阶段）；签收前复用既有测试矩阵或子计划文档记录「上游测试或设计锚点 → Rust 用例（或已登记的偏差与负责阶段）」。
  - **历史归档**：`docs/archive/` 与已合入的 `docs/superpowers/plans/` 仅作审计留档，默认不读入常规开发上下文。

## 搜索与技能

- 需要定位未知实现时优先使用 Semble `search`，按任务选择 `code`、`docs`、`config` 或 `all`。定位后直接打开返回的文件和行号。列出字面引用或 Semble 不可用时可用 `rg`。
- 按任务选择 `.agents/skills/` 中相关技能，使用前阅读对应的 `SKILL.md`。修复行为回归可用 `test-driven-development`，排查异常可用 `systematic-debugging`，交付前使用 `verification-before-completion` 核对结果。技能安装或更新时同步检视 `skills-lock.json`。

## 命令执行规范

- 优先直接调用 CLI，包括 `cargo test`、`cargo check` 和 `cargo clippy`，并保留 `--locked`。只有确实需要管道、重定向等 shell 功能时才使用 shell，避免额外套用 `/bin/zsh -lc`。
- 查询 GitHub Actions 或 PR 检查时，默认使用 `gh run list`、`gh run view` 或 `gh pr checks`，以 `--json` 选择字段并用 `--jq` 筛选。远端使用 SSH 主机别名时，通过 `--repo bluetoblack9/JueHArbitrate` 指定仓库。仅在 `gh` 缺失或无法完成查询时，使用 `curl` 配合 `jq` 查询 GitHub API，或查看 GitHub 页面。禁止用 `python3 -c` 解析 JSON。
- 常规测试直接读取命令输出。确需留存日志时，使用当前任务内可复用的固定路径，避免按每次运行生成唯一临时文件名。
- 功能等价时优先复用已获批的命令。确需提升权限时只申请完成当前操作所需的最小范围。禁止通过扩大授权范围或更换执行方式绕过沙箱或审批限制。

## 验证

在 `arbitrate-rs/` 根目录运行。开发时先跑受影响的测试，准备合并时按 [CI 工作流](.github/workflows/ci.yml) 核对项目门禁。

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

- 日常开发先跑受影响 crate 的定向测试加 `-- -q`；全量门禁可用 `-- -q` 压缩成功输出，仅在用例失败时针对单个失败用例去掉 `-q` 查看完整详情。查询失败 CI 日志优先用 `gh run view --job <id> --log-failed` 过滤关键报错行。
- 测试使用合成数据、临时目录和替身。HTTP fixture 使用本机回环端口。Windows PATH 测试经替身验证，避免改动真实注册表或 PATH。常规测试保持 fixture 原样，规格变更时才显式重新生成。
- 在验收记录中注明实际运行的平台和结果。将 Windows 交叉检查与原生构建及测试结果分别登记，三平台原生 CI 以 runner 的实际结果为准。

## Git 提交规范

遵循 [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/)。本项目使用 `<type>(<scope>): <subject>` 格式，`subject` 简明描述本次变更。

| `type` | 用途 |
| --- | --- |
| `feat` | 新增接口或功能 |
| `fix` | 修复缺陷 |
| `refactor` | 调整实现结构，保持对外行为一致 |
| `docs` | 仅更新文档 |
| `style` | 仅调整格式或排版，例如运行 `rustfmt` |
| `chore` | 更新构建配置、工具链或依赖 |

`scope` 优先使用受影响的 crate 或具体组件，例如 `core`、`llm`、`state`、`tui`、`cli`、`pathop`、`keymap`。涉及依赖、CI 或项目技能时，可分别使用 `deps`、`ci` 或 `skills`。

```text
feat(keymap): 支持加载用户键位配置
fix(pathop): 避免 Windows 用户 PATH 重复写入
chore(deps): 更新 workspace 的依赖锁定版本
```

## GitHub 集成流程

- 集成目标为 GitHub `main`。开始工作前切换到本地 `main`，只用 `git pull --ff-only origin main` 同步，然后从已同步的 `main` 创建功能分支。
- 在功能分支完成本地验证后提交并推送分支。等待对应实现提交 SHA 的 Linux、macOS、Windows 原生 CI 全部完成。
- 三个原生 CI job 通过后、发 PR 前，在功能分支更新 `docs/MIGRATION.md` §3 对应子计划行状态为「CI 已通过（待合并，实现 SHA ...）」并编写 `docs/archive/<batch>/README.md`（写明实现 SHA 与 CI 结果，直接相对链接 `docs/superpowers/plans/...` 计划原件与该计划的行为覆盖记录，避免重复复制整份计划快照）；若本次改动涉及全局契约或跨层契约变更，在**变更发生的同一 PR** 同步回写对应的权威文档（如 `docs/seek-rust-rewrite-plan.md` Global Constraints、`docs/DECISIONS.md`、`docs/m2-state-schema.md` 或 `docs/plans/m*.md` §3），再提交并推送。阶段进度汇总与延后清单留到大里程碑收口时更新。
- 仅文档改动（无代码、`Cargo.toml`/`Cargo.lock` 或 CI 配置变更）同样在独立分支评审无误后提交 PR；凡涉及代码变更必须先完成本地与三平台原生 CI 验证再合入。
- 在 GitHub 创建目标为 `main` 的 PR。PR CI 和评审通过后，在 GitHub 合并。需要在 `main` 历史中保留归档引用的实现 SHA 时，使用 merge commit。
- 合并后同步本地 `main`，确认功能分支已纳入 `main` 历史，再用 `git branch -d` 删除本地功能分支；并在后续同步或里程碑收口时将 `docs/MIGRATION.md` 对应状态补记为「已签收（PR #N，合并 SHA ...）」。
