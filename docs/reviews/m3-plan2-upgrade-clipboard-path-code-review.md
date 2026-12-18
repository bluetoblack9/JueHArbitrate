# Code Review Status

- 状态：**已通过（本地）**（2026-12-18）
- 目标计划及冻结基线：[M3 Plan 2](../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md) `r4`，正文第 1–193 行（含末尾换行）SHA-256 `747b424a74d8fd729dfca02934c1e9b80b81989fdcdfe58e53609edc6fa9e1a3`（已核验未变更）。
- 实施前基线及当前代码基线：
  - 实施前基线：`main @ d9e3e37937349c8f59ede664e92da158e56fe94e`
  - 首轮评审前基线：`86fcb03ccf8b218d3b7f2f2204ed048e3ebf946d`（含原实现 `eff19c1`，首轮的四文件修复随后纳入 `33874b4`）
  - 首次增量评审代码基线：`33874b4150bb41b343eeb3da6c9cbd3971898656`。本次开始时工作区干净，PR #22 与本地 HEAD 均为 `c9c0e39a102c1a11c665e6ff0f6dd54998995c89`，两次提交之间仅新增本记录。
  - 最终验收代码基线：`f5bf916af68fd2283b0b76344c6e86f4fed8713e`。相对 `c9c0e39` 的四文件差异与本地评审时一致，SHA-256 为 `28d381a92471de3a0a08056b095bd1582d58e60fbe77eaeb646712a40d5fb504`。本记录不纳入校验。
- 本次阶段：再次增量评审。依据用户复核请求、新 CI 结果和归档校验后重新按路径打开的变更进行定向检查。
- 常规预算：完整评审 2/3，首次增量评审 2/2。
- 后续阶段及本次实际轮次：再次增量评审 2/2。第一轮核对新提交、复现并修复 P0-02，第二轮复核文件生命周期、取消、断流与替换，完成本机验证。
- 完整评审覆盖及复核：已完成，继承前序 8 项任务的覆盖记录。本次同时复核 HTTP 预算与重定向、U1/U4 用例、剪贴板任务撤回及 PATH 回答解析。

```sh
git diff --binary c9c0e39a102c1a11c665e6ff0f6dd54998995c89 f5bf916af68fd2283b0b76344c6e86f4fed8713e -- src/upgrade/github.rs src/upgrade/github/tests.rs src/upgrade/mod.rs src/upgrade/tests.rs | shasum -a 256
```

## 已解决问题

| 编号 | 依据和影响 | 修复位置与验证 |
| --- | --- | --- |
| P0-01（继承） | C1 普通缓存叶目录若为符号链接，清理会删除目标目录内无关过期图片 | `crates/arbitrate-tui/src/clipimage.rs` 的 `secure_leaf` 校验普通缓存与临时叶目录，拒绝链接、Windows 重解析点 `0x400` 及 Unix 非私有目录；`linked_cache_leaf_never_collects_or_writes_to_its_target` 通过 |
| P1-01（继承） | C1/E3 在 macOS 上，受保护目录尚不存在时可用大小写变体绕过无盘保护 | `crates/arbitrate-tui/src/clipimage.rs` 的 `contains` 按组件折叠大小写双向拦截；`no_save_rejects_case_alias_before_creating_the_leaf` 通过 |
| P1-02（继承） | C1 阻塞线程池满时，已排队准备操作迟迟不响应取消，清理与检查可能超预算 | `crates/arbitrate-tui/src/clipimage.rs` 的 `grab` / `collect_stale` 协作撤回与复检；`cancelling_queued_preparation_does_not_wait_for_the_blocking_pool` 等用例通过 |
| P1-03（继承） | U3 等待安装的 future 被丢弃时，后台工作线程仍可能在稍后替换程序 | `src/upgrade/mod.rs` 的 `install_worker` 绑定 `CancelOnDrop` 子取消信号；`dropped_install_future_cannot_replace_target_later` 通过 |
| P1-04（继承） | U4 缺已配置渠道下真实 `SEEK_NO_UPGRADE_CHECK=0` 与跨进程重启证据 | `src/upgrade/tests.rs` 的 `startup_opt_out_and_cache_survive_restart` 验证子进程重启与缓存复用，通过 |
| P1-05（首次增量） | U1/U2/U4 的异常资产、编译身份、发布响应、重定向和缓存失效场景缺少断言 | `src/upgrade/tests.rs` 与 `src/upgrade/github/tests.rs` 已补齐相关用例，本次复跑通过 |
| P2 加固（首次增量） | HTTP 预算与错误正文、下载取消、剪贴板准备任务撤回、安装进度及 Windows CRLF 覆盖 | 继承 `33874b4` 中的 `Github::get`、`WithdrawOnDrop` 及相关测试。下载到解包的文件交接改见 P0-02 |
| P0-02（本次） | U2/U3 要求只从已验证的文件解包。`33874b4` 校验后关闭文件，工作线程按路径重新打开。用合成归档替换暂存目录项后，候选内容从 `verified` 变为 `unverified`，原代码断言失败 | `src/upgrade/github.rs` 的 `download` 在目标目录创建自动清理的临时文件，校验后将文件指针移回开头。`src/upgrade/mod.rs` 直接把同一文件交给解包器。取消或断流时等待已提交的写入结束。新增 `extraction_reads_only_the_verified_download` 核对候选字节和无关归档，Unix 同时断言校验后目录中没有暂存路径。取消测试改为在写入后通知，保留目标与目录快照断言 |

- 未解决 P0/P1：无。P1-DOC-01 已关闭，[迁移表](../MIGRATION.md#32-m3)与[归档](../archive/m3-plan2-upgrade-clipboard-path/README.md)已同步实现 SHA 和验收证据。
- 延后 P2：无（仅保留 3 项非阻塞测试可选微调，不影响正确性与交付）。
- 本次未完成改动与清理情况（如适用）：无。

## 任务和验收覆盖

按 `UPSTREAM-REFERENCE.local.txt` 核对锁定 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。完整映射沿用[计划行为覆盖表](../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#行为覆盖表)与[实施记录](../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#行为覆盖记录)，并补充上表本轮回归证据。

- **重写边界**：纯 Rust 实现与 Rust 测试基础设施，无 Go 依赖/工具链/执行入口；仅使用 `~/.arbitrate` 与 `.arbitrate`，无 `.seek` 回退或历史 Go 导入；冻结资产 `assets/{webfrontend.html,LICENSE,NOTICE}` 与 `tests/fixtures/events` 零字节变更（下表定向差异检查退出码为 0）；`arbitrate-core`/`arbitrate-state` 纯层边界与 `arbitrate-tui` 独立边界经 `dependency_graph --all-features`（9/9）验证。

## 验证结果

本机 macOS `aarch64-apple-darwin`，Rust 1.90.0。下表本地命令均在本次修复后运行，退出码为 0，涉及 HTTP 的测试只使用回环替身。

| 检查项 | 命令与范围 | 状态 | 关键证据 |
| --- | --- | --- | --- |
| 格式/编译/静态检查 | `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` | **通过** | 全部 exit 0，0 warnings |
| 冻结资产校验 | `git diff --exit-code d9e3e37 -- assets/webfrontend.html assets/LICENSE assets/NOTICE tests/fixtures/events` | **通过** | exit 0，零字节变更 |
| 升级模块测试 | `cargo test --locked -p arbitrate --lib upgrade -- -q` | **通过** | 44 passed, 0 failed, 1 ignored（`native_upgrade_child` 由父测试精确启动） |
| CLI 与 PATH 提示测试 | `cargo test --locked -p arbitrate --test cli_upgrade --test cli_scaffold --test cli_contract --test cli_install --test cli_pathprompt -- -q` | **通过** | 4 + 6 + 9 + 6 + 8 = 33 passed, 0 failed |
| 剪贴板与契约测试 | `cargo test --locked -p arbitrate-tui --lib clipimage -- -q` + `--test clipimage --test contracts -- -q` | **通过** | 7 + 10 + 1 = 18 passed, 0 failed |
| 核心路径与依赖图门禁 | `cargo test --locked -p arbitrate-core --test pathop -- -q` + `cargo test --workspace --all-features --locked --test dependency_graph -- -q` | **通过** | 22 + 9 = 31 passed, 0 failed |
| 全工作区测试门禁 | `cargo test --workspace --locked -- -q` | **通过** | 1,415 通过，0 失败，7 忽略。按 Cargo 测试目标汇总，剔除编译身份测试 3 次及 `skill_and_mgr` 6 次子进程重复输出 |
| 本次修复的三平台 CI | Linux、macOS、Windows 原生运行 | **通过** | `f5bf916` 的 Push CI `50209055480` 和 PR CI `50209061126` 均通过三平台检查。未另做 Windows 交叉检查 |

忽略项包括由父测试单独启动并验证的原生升级子用例、4 项须凭据的联网手测和 2 项按需生成数据的测试。本轮未更改依赖、构建脚本、冻结计划或资产。

## 本地代码评审结论

**通过**。实现提交 `f5bf916` 已通过三平台原生 CI，PR #22 的最终合并及签收状态见[迁移表](../MIGRATION.md#32-m3)。

- 已核对修复前 `c9c0e39` 的 Push CI `50188620188`，三平台通过。PR CI `50188633219` 的 Linux 和 Windows 通过，macOS 任务 `154779880307` 因托管 runner 未接单而取消，未执行任何步骤。本次查询未见 `33874b4` 单独的运行记录。
- `f5bf916` 的三平台验证覆盖 P0-02 修复。后续归档提交仅更新文档。
