# Code Review Status

- 状态：**已通过（本地）**（2026-12-18）
- 目标计划及冻结基线：[M3 Plan 2](../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md) `r4`，正文第 1–193 行（含末尾换行）SHA-256 `747b424a74d8fd729dfca02934c1e9b80b81989fdcdfe58e53609edc6fa9e1a3`（已核验未变更）。
- 实施前基线及当前代码基线：
  - 实施前基线：`main @ d9e3e37937349c8f59ede664e92da158e56fe94e`
  - 首轮评审前基线：`86fcb03ccf8b218d3b7f2f2204ed048e3ebf946d`（含原实现 `eff19c1` 及后续本地未提交修复 4 文件）
  - 最终验收代码基线：`feat/m3-plan2-upgrade-clipboard-path @ 33874b4150bb41b343eeb3da6c9cbd3971898656`（7 files changed, +709 / -73；本评审记录自身不纳入代码验收基线）
- 本次阶段：首次增量评审（承接前序完整评审 `2/3` 及未提交修复基线）
- 常规预算：完整评审 2/3，首次增量评审 2/2
- 后续阶段及本次实际轮次：无（本次增量评审第 1 轮双独立子代理全量对抗审计发现 0 P0 / 2 P1 / 6 P2 → 修复全部代码与测试问题 → 第 2 轮独立复核确认 0 剩余代码/测试 P0/P1 并重跑全量本地门禁）
- 完整评审覆盖及复核：已完成（全 8 项任务、36 个变更文件及全部增量修复均已完成独立复核）

## 已解决问题

| 编号 | 依据和影响 | 修复位置与验证 |
| --- | --- | --- |
| P0-01（继承） | C1 普通缓存叶目录若为符号链接，清理会删除目标目录内无关过期图片 | `crates/arbitrate-tui/src/clipimage.rs` 的 `secure_leaf` 校验普通缓存与临时叶目录，拒绝链接、Windows 重解析点 `0x400` 及 Unix 非私有目录；`linked_cache_leaf_never_collects_or_writes_to_its_target` 通过 |
| P1-01（继承） | C1/E3 在 macOS 上，受保护目录尚不存在时可用大小写变体绕过无盘保护 | `crates/arbitrate-tui/src/clipimage.rs` 的 `contains` 按组件折叠大小写双向拦截；`no_save_rejects_case_alias_before_creating_the_leaf` 通过 |
| P1-02（继承） | C1 阻塞线程池满时，已排队准备操作迟迟不响应取消，清理与检查可能超预算 | `crates/arbitrate-tui/src/clipimage.rs` 的 `grab` / `collect_stale` 协作撤回与复检；`cancelling_queued_preparation_does_not_wait_for_the_blocking_pool` 等用例通过 |
| P1-03（继承） | U3 等待安装的 future 被丢弃时，后台工作线程仍可能在稍后替换程序 | `src/upgrade/mod.rs` 的 `install_worker` 绑定 `CancelOnDrop` 子取消信号；`dropped_install_future_cannot_replace_target_later` 通过 |
| P1-04（继承） | U4 缺已配置渠道下真实 `SEEK_NO_UPGRADE_CHECK=0` 与跨进程重启证据 | `src/upgrade/tests.rs` 的 `startup_opt_out_and_cache_survive_restart` 验证子进程重启与缓存复用，通过 |
| P1-05（本轮） | U1/U2/U4 冻结计划显式要求的资产错名/扩展名/别名/缺重校验文件、运行期 `ARBITRATE_RELEASE_BUILD` 不可变、`draft`/`prerelease`/`null` 响应、>10 跳与首跳同主机跨仓去认证、非法初始 URL 零请求、负缓存节流复播及旧 RFC3339/缺字段/非法 tag 缓存失效缺少测试断言 | `src/upgrade/tests.rs:13-17,102-120,177-192,671-683,711-825` 与 `src/upgrade/github/tests.rs:450-570` 补齐全部安全与契约用例；`cargo test --locked -p arbitrate --lib upgrade` 43/43 通过（1 忽略子测试由父用例精确启动） |
| P2 加固（本轮） | HTTP 重定向前未拦截耗尽总预算（`Duration::ZERO`）与未收紧 header 超时；已认证/资产错误仍排干 512B 弃用正文；`Github::download` 双句柄 `reopen()` 与跨取消写盘窗口；`clipimage::grab` 直接 drop future 未撤回排队阻塞准备；U5 缺非 dry-run 安装进度断言；`cli_pathprompt` 缺 Windows CRLF 回归用例 | `src/upgrade/github.rs:128-191,216-288`（`checked_duration_since` + `headers.min(remaining)`、错误正文条件读取、`into_parts()` 单句柄 `TempPath` + 协作 `&CancelSignal`）、`src/upgrade/mod.rs:168-188`、`crates/arbitrate-tui/src/clipimage.rs:232-249`（`WithdrawOnDrop`）、`src/upgrade/github/tests.rs:572-595`、`src/upgrade/tests.rs:532-567`、`tests/cli_pathprompt.rs:247-273,317-322`；全部通过 |

- 未解决 P0/P1：代码/测试零未解决；文档项 **P1-DOC-01**（`docs/MIGRATION.md:55` 与 `docs/archive/m3-plan2-upgrade-clipboard-path/README.md:3` 仍记录旧提交 `eff19c1` 与旧 CI Run `50041870615`）须待提交 `33874b4150bb41b343eeb3da6c9cbd3971898656` 通过三平台原生 CI 后同步更新。
- 延后 P2：无（仅保留 3 项非阻塞测试可选微调，不影响正确性与交付）。
- 本次未完成改动与清理情况（如适用）：无。

## 任务和验收覆盖

按 `UPSTREAM-REFERENCE.local.txt` 核对锁定 Seek `cb27b90d2979f5f840526100b28ade586d034df9`。完整映射沿用[计划行为覆盖表](../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#行为覆盖表)与[实施记录](../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#行为覆盖记录)，并补充上表本轮回归证据。

- **重写边界**：纯 Rust 实现与 Rust 测试基础设施，无 Go 依赖/工具链/执行入口；仅使用 `~/.arbitrate` 与 `.arbitrate`，无 `.seek` 回退或历史 Go 导入；冻结资产 `assets/{webfrontend.html,LICENSE,NOTICE}` 与 `tests/fixtures/events` 零字节变更（`git diff --exit-code d9e3e37` exit 0）；`arbitrate-core`/`arbitrate-state` 纯层边界与 `arbitrate-tui` 独立边界经 `dependency_graph --all-features`（9/9）验证。

## 验证结果

本机 macOS `aarch64-apple-darwin`，Rust 1.90.0，均在最终代码提交 `33874b4150bb41b343eeb3da6c9cbd3971898656` 对应代码上新鲜实跑：

| 检查项 | 命令与范围 | 状态 | 关键证据 |
| --- | --- | --- | --- |
| 格式/编译/静态检查 | `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` | **通过** | 全部 exit 0，0 warnings |
| 冻结资产校验 | `git diff --exit-code d9e3e37 -- assets/webfrontend.html assets/LICENSE assets/NOTICE tests/fixtures/events` | **通过** | exit 0，零字节变更 |
| 升级模块测试 | `cargo test --locked -p arbitrate --lib upgrade` | **通过** | 43 passed, 0 failed, 1 ignored（`native_upgrade_child` 由父测试精确启动） |
| CLI 与 PATH 提示测试 | `cargo test --locked -p arbitrate --test cli_upgrade --test cli_scaffold --test cli_contract --test cli_install --test cli_pathprompt -- -q` | **通过** | 4 + 6 + 9 + 6 + 8 = 33 passed, 0 failed |
| 剪贴板与契约测试 | `cargo test --locked -p arbitrate-tui --lib clipimage -- -q` + `--test clipimage --test contracts -- -q` | **通过** | 7 + 10 + 1 = 18 passed, 0 failed |
| 核心路径与依赖图门禁 | `cargo test --locked -p arbitrate-core --test pathop -- -q` + `cargo test --workspace --all-features --locked --test dependency_graph -- -q` | **通过** | 22 + 9 = 31 passed, 0 failed |
| 全工作区测试门禁 | `cargo test --workspace --locked -- -q` | **通过** | exit 0，全 workspace 0 failed（含 69/69 + 1 ignored 根库单测及全部 crate 与集成测试） |
| 三平台原生 CI（新 SHA `33874b4`） | GitHub Actions `ubuntu-latest`（含 `cargo-deny` + musl `readelf`/`-version`/`--smoke`/`-upgrade-dry-run`）、`macos-latest`、`windows-latest` | **未执行（待推送 CI）** | 推送后由远端三平台原生 runner 实跑验收 |

## 本地代码评审结论

- **通过**（代码与测试层面无未解决 P0/P1）。
- 待完成的集成与签收事项：
  1. 推送提交 `33874b4150bb41b343eeb3da6c9cbd3971898656` 与本评审记录至 `origin/feat/m3-plan2-upgrade-clipboard-path`，等待三平台原生 CI 全绿；
  2. CI 全绿后，关闭 `P1-DOC-01`（同步更新 `docs/MIGRATION.md:55` 新实现 SHA 与 `[代码评审]` 链接，及 `docs/archive/m3-plan2-upgrade-clipboard-path/README.md` 新 SHA 与新 CI Run ID），再推进 PR #22 合并与签收。
