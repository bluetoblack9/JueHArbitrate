# M3.4–M3.5 Plan 5 交付归档

[执行计划](../../superpowers/plans/2026-12-20-m3-plan5-tui-integration.md) · [实施覆盖与验证记录](../../superpowers/plans/2026-12-20-m3-plan5-tui-integration.md#实施覆盖与验证记录) · [代码评审与回归验证](../../reviews/m3-plan5-tui-integration-code-review.md) · [跨层契约](../../plans/m3-tui.md#33-核心跨层-trait-与模块接口) · [迁移进度](../../MIGRATION.md#32-m3)

实现提交 `5dd71edeaa4a268312f7a68bb935823c0040dfeb` 接入交互式 CLI、29 个斜杠命令及 5 个别名、审批与问答、提炼审阅、附件和会话切换。两次推送仅在该实现上增加和更新代码评审记录。最终验收基线为 `d97855226fdb745a191753f7e4e495e00f409700`。

## 原生 CI

首次推送 `8ab96a7` 对应运行 `50779161326`，最终基线 `d978552` 对应运行 `50785492665`。两次运行均通过三个平台的格式检查、严格 Clippy 和工作区测试。

| 平台 | 首次 Job ID | 最终 Job ID | 专项结果 |
| --- | --- | --- | --- |
| Linux | `156700803127` | `156722453660` | 依赖审计、musl 静态链接检查、版本、未配置发布源的升级试运行和 Inline Spike 冒烟通过 |
| macOS | `156700803228` | `156722453145` | 工作区测试通过。本地 arm64 另行通过原生升级测试，见代码评审记录 |
| Windows | `156700802769` | `156722453942` | 原生构建通过。单独运行 `upgrade::tests::native_release_roundtrip`，恰好 1 项通过，覆盖运行中替换、重启与 `.old` 清理 |

升级测试使用回环服务与两版临时副本。正式发布源仍未配置，本次未执行在线门控。

合入 PR #25 后，[M3 收口补验](../../m3-test-matrix.md#收口补验) 在 `22d1b91` 上新增测试，提交 `0da5c54` 的推送运行 `50818146315` 全部通过。Linux `156833412766` 含依赖审计、musl 静态构建与冒烟，macOS `156833412315` 通过工作区测试，Windows `156833413035` 含原生构建与运行中升级、重启和清理。

`ccf9cc1` 补充第二次打开选择器前的实际模型断言，PR 运行 `50821159552` 三平台首次通过。推送运行 `50821143304` 的 Windows 任务 `156843728924` 首次在 `bgjob::foreground_head_tail_preservation_65k_overlap_and_128k_burst` 等待 65 KiB 输出进程 10 秒后仍为 `Running`，`cleanup_error=None`。同一提交仅重跑 Windows，任务 `156860750868` 通过工作区测试及运行中升级，三平台最终全部通过。未改动后台任务、超时或断言。

收口补验由 PR #26 合入（合并提交 `361cf2e`）。合入后的 `main` 通过 Linux、macOS 和 Windows 三个平台的原生 CI（运行 `50835929579`）。macOS 首次未获分配运行器，重跑通过。

## 真实终端手测

原清单的产品基线为 PR #25 合入后的 `main@22d1b91`。2026-12-22 收口时仅延后本节手测，清单各项均未实测。见[延后登记](../../deferred.md#m3-收口核对)。

后续执行时按[冻结计划 E3](../../superpowers/plans/2026-12-20-m3-plan5-tui-integration.md#e3--运行与签收) 和 [M3.5](../../plans/m3-tui.md#m35-阶段验收rust-交互行为自升级与三平台手测门禁) 记录日期、OS 版本、架构、终端版本、实际构建 SHA、操作、实测结果和证据位置。遇阻时写明原因与复测条件。

每个平台使用专用临时目录和可替换的原生可执行文件副本。将 `SEEK_HOME`、`SEEK_SESSIONS_DIR` 和当前项目分别指向临时目录内的独立目录，项目级数据留在该项目的 `.arbitrate`，证据也存入临时目录。普通 TUI 场景在真实终端启动 `arbitrate -provider compatible -base-url <回环模型地址> -model local`，用合成回复和测试图片。回环模型需返回足够填满滚动历史的中文与围栏代码块。Windows 输入行为依据本地锁定 Seek 提交 `cb27b90d` 的 `docs/guide-windows.md` 静态核对。

**升级取证**　在被测平台的真实终端从包含本次验收测试的检出版本运行下列命令。首次运行前按锁文件准备构建依赖。[E2 宿主](../../../src/upgrade/tests/roundtrip.rs) 在临时目录构建两版原生副本，以回环服务驱动升级和本机模型请求。核对终端中的版本、进程 ID、退出状态、试运行和替换前后的 SHA-256，以及 Windows 备份校验和清理结果。用例退出时自动清理，执行时留存终端记录。须分列实际操作、人工观察和自动断言，仅有 CI 日志时仍标待验。

```sh
cargo test --locked -p arbitrate --lib upgrade::tests::native_release_roundtrip -- --ignored --exact --nocapture
```

| 环境 | 操作与预期 | 实测结果 / 证据（补填） | 复测条件 |
| --- | --- | --- | --- |
| macOS Terminal.app / iTerm2 | 发送合成请求，滚轮回看并选中复制一段回复，缩窄再放宽窗口。预期能原生滚动和复制，中文、代码块对齐且无残影。复制测试截图后按 Ctrl+V，预期出现图片占位，提交展开为 `@<path>`。在 `$SEEK_HOME/keybindings.toml` 的 `[bindings]` 段设 `toggle-help = "f2"`，重启后在空输入框按 F2，预期打开帮助。 | 待验 · 实际终端的录屏、复制文本、图片占位和按键结果 | 具备真实终端、可读的图片剪贴板与中文代码块回复。 |
| Linux · Inline 与剪贴板 | 在真实终端用 musl 产物启动 TUI。先用 Wayland 的 `wl-paste` 粘贴测试 PNG，再在独立会话环境中令 `wl-paste` 不可用或无法读取 PNG，用可用的 X11 剪贴板及 `xclip` 重试。两次均应出现图片占位。空闲时按 Ctrl+C，预期退出后 shell 回显、输入和滚动正常。 | 待验 · 产物标识、两次抓图工具及结果、退出后终端记录 | 具备同 SHA 的 musl 产物、可用的 Wayland 与 X11 剪贴板，第二次可隔离 `wl-paste`，无需改系统 PATH。 |
| Linux · 升级试运行 | 对副本直接执行 `arbitrate -upgrade-dry-run`，预期因发布源未配置而非零退出，副本字节不变。再由 E2 宿主用回环源驱动 `-upgrade-dry-run` 请求，预期成功且副本字节不变。 | 待验 · 两次驱动方式、退出码、输出与前后哈希 | 分别记录 musl 产物和 E2 原生副本的构建目标。 |
| Windows Terminal · IME 与取图 | 在默认守卫设置下用中文 IME 输入候选词，按 Enter 确认。预期转发给 TUI 的 Enter 直接发送。剪贴板仅放测试截图，触发终端 Ctrl+V 粘贴动作，预期空 bracketed-paste 抓图并出现图片占位，提交展开为 `@<path>`。 | 待验 · IME 名称、发送记录、图片占位与粘贴事件 | 具备真实 Windows Terminal、中文 IME 和可触发空粘贴事件的剪贴板设置。 |
| Windows legacy conhost · 50 ms 守卫与覆盖 | 在真实 conhost 用终端原生粘贴注入合成 CRLF 文本，观察文字后小于 50 ms 的 Enter 留作换行，停顿后按 Enter 应发送。分别以 `SEEK_LEGACY_CONHOST_INPUT=0`、`=1` 重启复验关闭和开启，必要时设 `SEEK_KEYLOG` 为临时文件记录输入事件。 | 待验 · 宿主类型、覆盖值、事件间隔、换行或发送结果 | 具备真实 conhost 和能产生文字后紧接 Enter 的原生粘贴路径。 |
| Windows · 首次 PATH 提示 | 用隔离 Windows 用户和全新数据目录，确认副本目录不在用户与进程 PATH 中。通过完整路径启动副本，收到 `[Y/n]` 提示时输入 `n`，退出后以同样环境普通交互重启。预期只提示一次，用户 PATH 不变。本项启动不带 `-no-save`。 | 待验 · 两次启动日志、PATH 前后对照 | 复测需新建隔离用户或恢复专用测试数据的首次启动状态，保留副本目录不在 PATH 的前提。 |
| Windows · 运行中升级与重启清理 | 运行上面的 E2 命令。核对 0.1.0 旧进程在替换后仍存活，释放请求后正常退出。同一路径显示 1.2.3，版本查询后 `arbitrate.exe.old` 仍与旧版一致，新版普通启动后仅清理该备份。 | 待验 · 记录驱动方式、进程 ID、版本、哈希和清理结果 | 在原生 Windows 上重跑 E2，使用新建的隔离副本。 |
