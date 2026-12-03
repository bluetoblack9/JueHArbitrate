# M3 — TUI（arbitrate-tui）+ upgrade

> 状态：**占位概要**。详细工作拆分在本阶段开工前编写（首周先做技术 spike）。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约隐含包含）。前置：M2。

## 阶段概述

参考 `internal/tui` 全量（11k 行，60+ 文件，Bubble Tea v2 Elm 架构）+ clipimage + skilldistill + upgrade + askuser UI 侧 + keymap 渲染层，用 Rust 重写约 ~14k 行对应能力。ratatui+crossterm 实现 Model/Msg/update/view；交互场景直接重写为 Rust TestBackend+insta 快照与状态断言，不运行 teatest 或采集 Go 渲染输出。TUI 只读取 Rust 自有状态。

**首周 spike（先于全面移植）**：① tokio select! 事件循环（终端输入/agent 事件流/通知/调度事件合流，M4 尚未实现的事件使用 Rust 替身；验证取消与背压）；② Rust Markdown 渲染候选（pulldown-cmark+syntect、termimad/自写）按预先定义的文本/布局规格验收，不运行 glamour 或采集 Go 渲染输出；③ Elm 映射约定。

**渲染 spike 门禁**：先定义固定终端宽度、颜色模式与样例，覆盖标题/列表/引用、代码高亮、长行换行、中文/宽字符及窗口 resize；用 Rust TestBackend/文本与单元格断言、人工审查的 Rust 快照和三平台终端手测验收。先满足可读性与无溢出/无残留，再确定渲染器；不能仅录制当前输出自证，也不要求与上游像素/字节相同。

**核心约束**：statusbar 显示命中率+锁定成本+峰谷倒计时；全部斜杠命令（含 /restore、code-review 内置技能接线）；goal/subagent 面板留 trait 占位（M4 注入，约束 12）；suggester placeholder 渲染；upgrade sha256 校验+原子替换+24h 检查缓存。

## 独立发布与升级契约（总纲约束 14）

- M3 定义构建期 `RELEASE-CHANNEL.json`，由 CLI、TUI 与 M6 打包流程共用。字段包括 `owner`、`repo`、`tag_prefix`（v）、`artifact_prefix`（arbitrate）、`archive_binary`（arbitrate / Windows 为 arbitrate.exe）、`archive_template`、`checksum_template`、`targets`；发布源必须是 arbitrate-rs 自身发布仓库，禁止使用 whyiyhw/seek，也不得从上游 tag 推断 Rust 有可用更新。
- Rust 独立 SemVer，根 Cargo.toml 包版本为 `<major>.<minor>.<patch>`，发布 tag 为 `v<version>`；比较前去掉 tag 的 v 前缀，dev 构建默认禁止自覆盖。UPSTREAM-REFERENCE.txt 只记录源码参照，不表示数据兼容。升级比较仅涉及同一 Rust 发布渠道，不把上游新 tag 当作 Rust 发行版；升级用例和模拟 release 服务由 Rust 实现。
- 资产命名固定为 `arbitrate_<version>_<os>_<arch>.tar.gz`（Windows 用 `.zip`），`version` 不含 v；包内文件名为 arbitrate / arbitrate.exe；校验文件为 `arbitrate_<version>_checksums.txt`，按完整资产名查找 SHA-256，禁止任意包内二进制兜底。
- 平台映射：darwin/amd64 → x86_64-apple-darwin，darwin/arm64 → aarch64-apple-darwin，linux/amd64 → x86_64-unknown-linux-musl，linux/arm64 → aarch64-unknown-linux-musl，windows/amd64 → x86_64-pc-windows-msvc，windows/arm64 → aarch64-pc-windows-msvc；不得直接把 Rust target triple 当成 Go 风格资产后缀。
- 开发构建允许 owner/repo 未配置；此时自动检查跳过，显式 `-upgrade/-upgrade-check/-upgrade-dry-run/-upgrade-force` 与 `/upgrade` 清晰报错，不发送查询、不替换文件。force 仅允许覆盖 dev 版本保护，不能绕过发布源、平台、资产名或 checksum 检查。
- 未发布时可用模拟 release 服务验证协议；M6 正式发布构建必须配置实际 Rust 仓库并通过预检，空身份/占位身份不得发布。配置、Rust 版本与上游基线分别进入构建清单；24h 检查缓存绑定发布源，换渠道不能重用旧答案。

## 范围包

tui（全部）· askuser(UI 侧) · clipimage · keymap(渲染) · skilldistill · upgrade · cmd/seek upgrade flags · Windows 首次交互启动 PATH 提示

阶段边界：`-install` flag（按总纲顺序在 provider/session 初始化前短路）已由 M2 交付；M3 仅接交互 PATH 提示，复用 M0 pathop，不重复实现该 flag 的处理。技能提炼调用 agent 中的模型编排，state 不依赖 provider。Rust 初始版本沿用 M0 的 0.1.0，本阶段补齐升级渠道与版本比较。

## 阶段末交付物

完整交互 TUI；`/plan /undo /redo /restore /distill --dry-run /upgrade`、图片粘贴、@file/@img.png/@report.pdf(@rich:)、建议回复 placeholder 全可用。

## 验收概要

- Rust TestBackend/状态转换测试覆盖交互场景；快照按明确布局期望审查，不与 Go 输出比较；三平台终端手测清单（含 guide-windows 场景）
- upgrade：`-upgrade/-upgrade-force/-upgrade-dry-run/-upgrade-check` + TUI `/upgrade`（参数以 Go 该入口的解析规则为准）；SEEK_NO_UPGRADE_CHECK 与 dev build 跳过语义
- 模拟 release 验证六目标资产选择、包内文件名、校验、dry-run 不修改、原子替换、Windows 旧文件清理；一次 arbitrate 旧版本 → 新版本升级后可执行且版本正确
- 拒绝上游 seek 发布源、未配置发布源、缺失资产/错误 checksum；所有拒绝均保留原二进制，CLI 非零退出、TUI 明确显示错误；CLI/TUI 使用同一发布配置及缓存身份

## 关键风险

glamour 渲染等价物（最高风险，spike 前置）；bubbles 组件缺失需自写；Elm 消息流映射遗漏。对策：spike 门禁 + 逐块移植（styles→消息流→输入区→命令→模态→plan→面板）。
