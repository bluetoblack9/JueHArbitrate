# M3.1 Plan 2 交付归档

实现提交 `f5bf916af68fd2283b0b76344c6e86f4fed8713e` 通过 Push CI `50209055480` 和 PR CI `50209061126` 的 Linux、macOS 与 Windows 原生门禁。合并状态见[迁移记录](../../MIGRATION.md#32-m3)。

[Plan 2 执行计划](../../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md) · [行为覆盖与验证](../../superpowers/plans/2026-12-17-m3-plan2-upgrade-clipboard-path.md#实施覆盖与验证) · [代码评审](../../reviews/m3-plan2-upgrade-clipboard-path-code-review.md)

## 验收范围

四个升级开关在 provider 和会话初始化前分发。升级器按编译时渠道选择发布资产，核对 SHA-256、解包并在同目录替换，后台检查复用渠道绑定的 24 小时缓存。默认发布源为空，正式仓库与发布流水线归 M6。剪贴板图像和文本读取、Windows 首次交互 PATH 提示已交付适配器与替身测试。按键和宿主集成分别归 Plan 4、Plan 5。

## 原生验证

| 平台 | 通过项 |
| --- | --- |
| Linux | 格式、严格 Clippy、工作区测试、依赖审计、musl 构建与静态链接检查。验证版本、Inline Spike 和未配置渠道的 `-upgrade-dry-run` 输出与退出码。 |
| macOS | 格式、严格 Clippy、工作区测试，包括临时程序副本自替换及新程序版本检查。 |
| Windows | 原生构建、格式、严格 Clippy、工作区测试，包括运行中程序的 `.old` 交接及普通启动清理。PATH 用例使用内存后端。 |

首轮 `50036479010` 的 Windows Clippy 报告剪贴板目录创建器存在仅在 Unix 需要的可变绑定。`eff19c1` 将 Unix 的权限设置与其他平台的目录创建分开，保留 Unix `0700`。本机 macOS arm64 修正后复跑格式、Clippy 和 23 项剪贴板、端口及 PATH 相关测试，均通过。

增量评审确认，校验后按路径重新打开归档可能读到已被替换的文件。`f5bf916` 让下载、校验和解包使用同一文件句柄。回归测试覆盖归档身份、下载取消和断流清理，三平台工作区测试均通过。
