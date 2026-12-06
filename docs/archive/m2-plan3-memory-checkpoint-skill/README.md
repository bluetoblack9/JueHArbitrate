# M2.1 Plan 3 交付归档

本批交付项目记忆与 Soul、Git 与 File CAS 双层检查点、技能加载与遥测，以及技能包安装、恢复发布和草稿箱。上游 Go 行为按 `cb27b90d2979f5f840526100b28ade586d034df9` 静态核对，验收使用 Rust 测试和合成 fixture。

- 实施基线为 `6420715bee8457adc7c8986b16173e8a2534c9f6`，即并入 Plan 2 的远端 `main`。功能分支为 `feat/m2plan3`。
- 冻结实现提交为 `d9dd57a6f0c4264c7923f8da063986c62a0f8258`。归档提交与实现提交的 CI 分别核对。
- [r5 计划原件](../../superpowers/plans/2026-12-03-m2-plan3-memory-checkpoint-skill.md) · [上游测试与设计锚点对照](../../superpowers/plans/2026-12-03-m2-plan3-memory-checkpoint-skill.md#行为覆盖记录上游测试与设计锚点--rust-验收用例) · [权威 M2 Schema](../../m2-state-schema.md) · [验收矩阵](../../m2-test-matrix.md)

## 任务与回归证据

| 任务 | 实现提交 | 先失败、后通过的 Rust 验收 |
| --- | --- | --- |
| 1．原子写和 Schema | `ef9bc18`、`d7d5636`、`477e217` | 注入改名失败，验证旧文件保留和 `.tmp` 清理。复评补测私有模式暴露、末级目录链接和 `..` 保持既有权限。 |
| 2．记忆、归档与 Dream | `1459083`、`4ff0c7d` | `oversized_record_preserves_memory` 和 `archive_retries_once_after_active_publish_failure`。覆盖已发布历史、活动索引发布中断后只读报错、持久化重开恢复及摘要冲突时保留两侧。 |
| 3．Soul 与项目身份 | `220c397`、`39d5cdb`、`50df88e` | `soul_maintenance_preserves_custom_sections` 验证 Notes 和围栏示例在维护中完整保留。复评补上记忆标记陈旧、重开与 GC 归档断言。 |
| 4．Git 与 File CAS | `6a3bb98` | `file_cas_undo_redo_roundtrip_and_new_write_truncates_redo_across_reload` 与 `file_cas_recovers_after_index_publish_failure`。另验证严格意图读取、持锁句柄、跨管理器编号、重启屏障和精确 Git 引用。 |
| 5．技能加载与遥测 | `460ae15` | `manifest_excludes_body_and_flattens_description`、`stats_writer_rejects_unknown_schema_without_writes` 和 `stats_rejects_empty_skill_on_write_and_skips_on_read`。另验证日志缺行尾时重新追加及并发读取。 |
| 6．技能包与损坏矩阵 | `0646601` | `reserved_install_metadata_is_rejected_before_preview`、`commit_publish_failure_preserves_stage_and_target` 和 `install_intent_rejects_invalid_raw_json_without_fetching_or_mutating`。覆盖跨进程目标锁、回滚失败后协调、暂存摘要核验及安装后清理重试。 |

四类恢复意图均从磁盘原始 JSON 进入恢复路径。测试逐项验证必填键、显式 `null`、重复键、对象结构和业务矛盾。Git 和 File CAS 的合法嵌套记录保留各自 v1 字段契约。坏意图留存，拒绝相关恢复写入。

## 实现复评补充

| 任务 | Rust 回归覆盖 |
| --- | --- |
| 1．原子写 | `workspace_can_replace_a_file_with_a_full_length_basename` 验证文件名达到文件系统上限时仍可原子替换，并清理临时文件。 |
| 3．Soul | `truncation_reserves_the_actual_notice_without_cutting_a_bullet` 验证预留预算偏小时，截断提示仍保持完整，并按整条删除超限条目。 |
| 4．检查点 | File CAS 回归覆盖发布前拒绝后重开无虚假审计、无效显式目标保持其他待恢复事务原样、大小写别名保留未完成捕获保护，以及拒绝经链接祖先匹配旧索引。Git 回归验证预览保持私有状态、工作区及实际 Git 索引原样，并校验精确引用。 |
| 6．技能包 | 安装冲突用例验证目标、备份、未发布副本和意图均保留，且未调用拉取替身。tar 回归覆盖跳过的 `.git` 内容、PAX 扩展内容和扩展条目纳入限额，验证恰好 32 MiB 有效内容可导入，以及 PAX 大小覆盖和 GNU 稀疏条目后的内容仍可读取。 |

复评实现提交为 `3cd1638`、`7fb0eb5`、`fb25bda` 和 `ff42d3d`。在 `aarch64-apple-darwin` 上重新运行工作区锁定测试，797 项通过、0 失败、5 项按配置忽略，另有 6 次子进程测试通过。其中检查点 40 项，技能包 51 项，Plan 3 损坏矩阵 8 项。格式检查、工作区严格 Clippy、Windows GNU 目标的全目标 Clippy 交叉检查及全特性依赖图均通过。

路径不存在时沿用索引中的文件名拼写定位历史。例如，撤销创建后请以原文件名的大小写拼写重做。

## 本地验收

环境为 `aarch64-apple-darwin`，Rust `1.90.0 (1159e78c4 2025-09-14)`。

| 门禁 | 结果 |
| --- | --- |
| `cargo fmt --check --all` 与 `git diff --check` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --workspace --locked -- -q` | 782 项通过、0 失败、5 项按配置忽略。另有 6 次 Rust 子进程运行各通过 1 项同目标串行验证。 |
| 依赖图默认构建与 `cargo test --locked --test dependency_graph --all-features -- -q` | 各通过 8 项。`arbitrate-state` 的跨 crate 依赖边界与 JSON 键顺序门禁保持通过。 |
| `git diff --exit-code 6420715 -- assets/webfrontend.html assets/LICENSE assets/NOTICE assets/builtin-skills` | 冻结资源零差异 |
| `cargo clippy -p arbitrate-state --all-targets --locked --target x86_64-pc-windows-gnu -- -D warnings` | Windows GNU 目标交叉检查通过 |

定向结果包含 [检查点](../../../crates/arbitrate-state/tests/checkpoint.rs) 34 项、[记忆与 Soul](../../../crates/arbitrate-state/tests/memory_soul.rs) 11 项、[项目身份](../../../crates/arbitrate-state/tests/project_identity.rs) 4 项、[技能包](../../../crates/arbitrate-state/tests/skill_and_mgr.rs) 44 项，以及 [Plan 3 损坏矩阵](../../../crates/arbitrate-state/tests/corruption_state.rs) 8 项。M2.0 已有契约测试通过。

## 三平台原生 CI

实现首轮推送 `0646601` 的 Windows 原生构建通过，Clippy 检出 Windows 专用分支的多余 `return` 和清除只读属性的 lint。`05a084f` 修正这两处，并在 Git fixture 固定 LF。 [首轮 Windows 日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47489903149/job/145580013511)

`05a084f` 的 Windows 原生构建与 Clippy 通过。项目身份测试将归一化路径与标准库保留 `\\?\` 前缀的输出直接比较，导致测试失败。`d9dd57a` 改为验证物理路径等价，保留独立的前缀归一化断言，并修复旧目录 fixture 的 JSON 转义。 [第二轮 Windows 日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47491524959/job/145585131416)

冻结 SHA `d9dd57a` 的 Push 三平台全部通过。 [实现 CI](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47495802121)

| Runner | 结果 | 证据 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`，格式、严格 Clippy、工作区锁定测试、`cargo-deny` 与 `x86_64-unknown-linux-musl` 检查 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47495802121/job/145598511963) |
| `macos-latest` | `completed / success`，格式、严格 Clippy 与工作区锁定测试 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47495802121/job/145598512110) |
| `windows-latest` | `completed / success`，Windows 原生构建与链接、格式、严格 Clippy 和工作区锁定测试 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47495802121/job/145598512120) |

## 后续联动

- 场景 #6 由 Plan 2 的 [损坏矩阵](../../../crates/arbitrate-state/tests/corruption.rs) 和本批 [损坏矩阵](../../../crates/arbitrate-state/tests/corruption_state.rs) 共同覆盖。
- Plan 5 的文件工具适配从同一待完成句柄发布新文件或原子替换，以便 File CAS 验证实际文件身份。M2.0 的 `Snapshotter` 签名保留。
- Plan 6 承接记忆钩子、提示词注入及场景 #8 中移动项目后 hooks 与 MCP 的重新授权。Plan 3 的项目标记和路径哈希隔离已验收。
