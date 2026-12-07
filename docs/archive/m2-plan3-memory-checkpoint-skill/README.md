# M2.1 Plan 3 交付归档

本批交付项目记忆与 Soul、Git 与 File CAS 双层检查点、技能加载与遥测，以及技能包安装、恢复发布和草稿箱。上游 Go 行为按 `cb27b90d2979f5f840526100b28ade586d034df9` 静态核对，验收使用 Rust 测试和合成 fixture。

- 实施基线为 `6420715bee8457adc7c8986b16173e8a2534c9f6`，即并入 Plan 2 的远端 `main`。功能分支为 `feat/m2plan3`。
- 冻结实现提交为 `dc9409d33b0f5e50517b4fc3de489d8c25129d39`。归档提交与实现提交的 CI 分别核对。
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

首轮复评实现提交为 `3cd1638`、`7fb0eb5`、`fb25bda` 和 `ff42d3d`。二轮终审修复与测试补齐提交为 `ecc0589`、`4065b0b`、`b9b6dc9` 和 `dc9409d`：

| 模块 | 二轮终审修复与测试补齐 |
| --- | --- |
| 检查点（`ecc0589`、`dc9409d`） | Windows `open_read_lock` 移除 `.write(true)` 保持只读共享锁；File CAS 在 `remove_file` 前调用 `VerifiedTarget::release_file` 释放活动句柄，避免 Windows `STATUS_DELETE_PENDING`；抽取 `ensure_no_pending_key`；补齐 9 项集成测试（跨平台实时 `Create → undo → redo`、`on_session_end` 中止与清理、CAS blob 去重、非法索引目标、显式 `null` 序列化、多步部分回滚 / redo `ExternalModification`、`cancel_snapshot`）；`dc9409d` 修正大小写别名用例在 Windows 下的原生路径分隔符。 |
| 记忆与 Soul（`4065b0b`） | `fence_open` 按 CommonMark §4.5 拒绝反引号信息串含 `` ` ``；`raw_body` 与 `frontmatter::split` 对齐跳过 `---` 前导空白；`set_sections` 单次解析并按偏移逆序替换避免索引错位；补齐 `soul`/`tokens`/`merge`/`maintenance`/`project` 单测、项目局部 `.seek/project-id` 忽略、跨项目隔离与 `TempDir` RAII 清理。 |
| 技能、遥测与包管理（`b9b6dc9`） | `validate_tar_payload` 继续扫描文件末尾到首个全零 EOF 块之间的尾部 PAX/GNU 扩展头并纳入条目与字节上限；`ArchiveExtractor::finish` 复用 `rename_with_retry`；`StageStore::prepare_install` 在 `StageDigestMismatch` 时清理被篡改暂存目录；统一裁剪 `opts.source` 并将空 `resolved_commit` 归一化为 `None`；补齐 16 项技能包集成测试及 `skill`/`skillstats`/`stage` 单测。 |

路径不存在时沿用索引中的文件名拼写定位历史。例如，撤销创建后请以原文件名的大小写拼写重做。

## 本地验收

环境为 `aarch64-apple-darwin`，Rust `1.90.0 (1159e78c4 2025-09-14)`，验证冻结实现 `dc9409d33b0f5e50517b4fc3de489d8c25129d39`。

| 门禁 | 结果 |
| --- | --- |
| `cargo fmt --check --all` 与 `git diff --check` | 通过 |
| `cargo clippy --workspace --locked -- -D warnings` | 通过 |
| `cargo clippy -p arbitrate-state --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --workspace --locked -- -q` | 847 项通过、0 失败、5 项按配置忽略；另有 6 次 Rust 子进程运行各通过 1 项同目标串行验证（合计 853 项通过）。 |
| 依赖图默认构建与 `cargo test --locked --test dependency_graph --all-features -- -q` | 各通过 8 项。`arbitrate-state` 的跨 crate 依赖边界与 JSON 键顺序门禁保持通过。 |
| `git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE assets/builtin-skills Cargo.toml Cargo.lock` | 冻结资源与依赖清单零差异 |
| `cargo clippy -p arbitrate-state --all-targets --locked --target x86_64-pc-windows-gnu -- -D warnings` | Windows GNU 目标交叉检查通过 |

定向结果包含 `arbitrate-state` 单元测试 146 项、[检查点](../../../crates/arbitrate-state/tests/checkpoint.rs) 49 项、[记忆与 Soul](../../../crates/arbitrate-state/tests/memory_soul.rs) 11 项、[项目身份](../../../crates/arbitrate-state/tests/project_identity.rs) 6 项、[技能包](../../../crates/arbitrate-state/tests/skill_and_mgr.rs) 67 项、[Plan 3 损坏矩阵](../../../crates/arbitrate-state/tests/corruption_state.rs) 8 项，以及 M2.0 既有契约测试（[contracts.rs](../../../crates/arbitrate-state/tests/contracts.rs)）1 项全部通过。

## 三平台原生 CI

早期迭代中，`0646601`→`05a084f`→`d9dd57a` 解决了 Windows 专有 Clippy lint、Git fixture LF 换行与 `\\?\` 路径比较，并在 `d9dd57a` 首次三平台通过（[历史实现 CI](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47495802121)）。

二轮终审修复推送 `b9b6dc9` 的 `ubuntu-latest` 与 `macos-latest` 全部通过；`windows-latest` 检出既有测试 `checkpoint_case_alias_uses_the_same_path_history_after_reopening` 在 `target_cases.rs` 中硬编码 `/` 拼接路径导致与 Windows 规范化索引键不匹配（[Windows 日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47739894209/job/146368445214)）。`dc9409d` 改为使用平台原生 `Path::join` 拼接后重新推送。

冻结实现 SHA `dc9409d33b0f5e50517b4fc3de489d8c25129d39` 的 Push 三平台原生 CI 全部通过。 [实现 CI](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47740612063)

| Runner | 结果 | 证据 |
| --- | --- | --- |
| `ubuntu-latest` | `completed / success`，格式、严格 Clippy、工作区锁定测试、`cargo-deny` 与 `x86_64-unknown-linux-musl` 检查 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47740612063/job/146370690658) |
| `macos-latest` | `completed / success`，格式、严格 Clippy 与工作区锁定测试 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47740612063/job/146370691060) |
| `windows-latest` | `completed / success`，Windows 原生构建与链接、格式、严格 Clippy 和工作区锁定测试 | [原生 job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/47740612063/job/146370691115) |

## 后续联动

- 场景 #6 由 Plan 2 的 [损坏矩阵](../../../crates/arbitrate-state/tests/corruption.rs) 和本批 [损坏矩阵](../../../crates/arbitrate-state/tests/corruption_state.rs) 共同覆盖。
- Plan 5 的文件工具适配从同一待完成句柄发布新文件或原子替换，以便 File CAS 验证实际文件身份。M2.0 的 `Snapshotter` 签名保留。
- Plan 6 承接记忆钩子、提示词注入及场景 #8 中移动项目后 hooks 与 MCP 的重新授权。Plan 3 的项目标记和路径哈希隔离已验收。
