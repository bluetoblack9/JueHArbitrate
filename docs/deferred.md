# 上游 Go 源码清理

现有 `reference/upstream/` 归档包含以下三个文件，保留现状。后续开发涉及相应功能时，从锁定的本地 Seek 只读核对行为，用 Rust 自有夹具或生成器覆盖所需功能，并核对归档引用后处理存量文件。禁止将这些文件接入构建、测试、安装或发布流程。[总纲](seek-rust-rewrite-plan.md#重写与评审边界)

- 文档搜索索引生成器 `scripts/gendocssearch/main.go`
- 评测样例 `eval/cases/read-tail-fact/testdata/app.go` 和 `eval/cases/read-whole-file/testdata/server.go`

# 延后登记（计划 1 末）

- core 15 包实现与测试：计划 2（批A）/ 计划 3（批C）/ 计划 4（批B+D）
- 类型化 core 配置/消息样例：随计划 2–4（D12）；场景清单已登记 docs/m2-scenarios.md
- state 重启/resume、distill 基础能力、sysprompt 适配、-install flag 与短路测试：M2
- keymap 集成场景：M2/M3；Windows 交互 PATH 提示：M3
- friction/fileroute：M2；schedule_wakeup/routines：M4
- 冻结前端契约提取与接口适配：M5（开工前置）
- CI 三平台远端结果已签收。验证提交为 `527ec07`，见[计划 4 交付归档](archive/m0-plan4/README.md#三平台原生-ci-签收)
- 旧 Go 文件/记录兼容测试：明确排除（总纲约束 4/11），不移植
- YAML crate 定案：不引入（计划 2 D2-5）——上游 frontmatter 为手写 4 形状解析器，Rust 移植 std-only
- agenttypes load 逐条目目录 IO 错误静默跳过（filter_map(Result::ok)）：计划 2 Task 6 评审 Important 发现，用户裁决按计划接受——上游 Go os.ReadDir 整目录报错，Rust 单条目错误罕见且新分支不可移植测试；需加强启动诊断时改 match 计入 errors

# 延后登记（计划 3 末）

- Message/ChatResponse 等共享领域类型已在 M1.0 交付（`7be0c23`），各 provider 的 wire 编解码由后续批次实现。[M1.0 签收](m1-provider-contract.md#m10-签收)
- opencatalog 刷新安装入口接线：M1（set_model_rates/set_limits 已建 + 合成 id 测试）
- Tracker 生产接线（agent TurnEnd → record/set_base/seal/record_flat_cost）：M2
- 锁定成本持久化接线（M2 保存 cumulative()+cumulative_cost()，resume 经 set_base_locked 恢复；平价成本折叠进总额）：M2（D3-9 契约已建）；token-only 近似路径（set_base）仍丢失平价成本——上游天花板保留
- adopt_child 生产调用方（subagent spawn）：M4
- `tts_billable_chars` 和 `TTS_MAX_BILLABLE_CHARS` 已在 M1.0 交付（`c735b50`），批 D 接入 TTS 请求验证与计费。[M1.0 签收](m1-provider-contract.md#m10-签收)
- TurnRecord 的 model/tier 审计字段：M2 会话导出需要时再加（D3-5）
- core Cargo.toml 尾换行：M1 批（计划 2 遗留 hygiene 组）
- serde_json dev-dep 冗余声明清理：M1 批（计划 3 Task 1 评审 minor，normal deps 已对集成测试可见，dev-dep 条目为功能性 no-op；与尾换行同批 1 行改动）
- seal() extra_cost≠0 且 ≥2 轮时浮点重结合 ~1 ulp 显示漂移：计划 3 终审 minor（brief 逐字上游形状，D3-7 左结合已满足）；该路径变用户可见时补 doc 注释或容差回归测试

# 延后登记（计划 4 末）

[计划 4 交付归档](archive/m0-plan4/README.md)记录 `a6f7b3d` 的任务映射和最终本地验收结果。

- Windows `-install` 接线归 M2，交互 PATH 提示归 M3。M0 已实现平台辅助和可注入后端。UNC host/share 段的 `..` 保护归 M3。PATH 比较目前采用 ASCII 大小写折叠，Unicode 路径的比较规则待 Windows 接线时确认。
- keymap CLI 和 TUI 集成归 M2/M3。M0 解析范围限于单层段与字符串键值，仅加载 `[bindings]`。完整 TOML 语法和非 ASCII 警告引号细节暂不纳入。
- i18n 格式化器忽略多余实参，`%q` 的 Unicode 可打印判定采用 Rust 近似。后续调整语言解析时补 `config_lang` 与 `LC_ALL` 均有效且冲突的用例。
- projectmd 调用方在 M2 接线时传入已解析的工作目录，并明确非常规文件、输入读取上限与截断原字节计数。后续调整查找时补第五个候选可见、第六个不可见的边界用例。
- M2 Plan 5 已为 `edit` 接上 diff 输入限制。原文和候选各限 1 MiB，LCS 矩阵限 1,000,000 单元。pathop 若引入异步工作或变更写入顺序，再给替身增加完整的操作顺序断言。
- 本地验收代码 `b9a7009` 在 Rust 1.90.0 的 macOS 工作区通过 290 项测试，1 项原有生成器测试保持忽略。格式、严格 clippy、Windows GNU 目标含测试的 check 与严格 clippy、Linux musl 目标 check 均通过。此处为本地验收阶段记录，后续原生 CI 结果见交付归档。
- 复评追加的回归使 macOS 工作区测试增至 294 项通过、0 失败、1 项原有忽略。Windows `-install` 接线应处理 `ProcessPathUpdate` 的部分成功状态：注册表若已写入便保留，按请求发出通知，重试可补齐当前进程 PATH。Windows 原生构建和测试已作为 M0.4 签收的一部分通过。

# 延后登记（M1.4 末）

M1（Provider 层）已完成 M1.0–M1.4 全部交付与三平台原生 CI 验收（实现提交 `d9b5066`，详见 [M1.4 交付归档](archive/m1-stage-acceptance/README.md) 与 [M1 Provider 契约与验收](m1-provider-contract.md#m14-阶段验收与签收)）。

## 本阶段已关闭事项

- `opencatalog` 获取、解析、原子磁盘缓存与 `Catalogue` 运行时覆盖表发布 API 已在 M1.3 批 F 交付并验证。
- `tts_billable_chars` 与 `TTS_MAX_BILLABLE_CHARS` 已在 M1.0 交付并在 M1.1 批 D 接入 TTS 请求预检与计费。
- `crates/arbitrate-core/Cargo.toml` 尾换行与冗余 `serde_json` dev-dep 均已核实清理完毕。
- 共享回环测试设施 `tests/support/mock_http.rs` 的 `SseUntilDisconnect` 写端断连竞态与 DeepSeek 工具端点专项超时回归已在 M1.4 关闭。

## 移交后续阶段与手工门控

- **M2（状态 + 工具 + headless agent）**：`buildProvider` / lane 与 endpoint 优先级解析；通用 `llm::Message` 视图投影与附件未透传提示文案；`Anthropic` `max_tokens` 0→16384 归一化；OpenCode lane 强制传递 `x-opencode-session`；`strip_reasoning_content` → `resolve_images` / `resolve_files` 发送前编排；FIM 接入 edit 快路径、Search 接入 websearch 工具；`opencatalog` 启动时读取 `SEEK_OPENCODE_CATALOG`、安装可用缓存与后台刷新；`Tracker` 生产记账与锁定成本持久化恢复；`state` 磁盘 schema、`fileroute` 与资产库。
- **M3（TUI + upgrade）**：`/model refresh` 与模型选择器 UI 接入 `Catalogue::rows()`；keymap 与 Windows 交互 PATH 提示集成。
- **M4（编排）**：`Tracker::adopt_child` 接入子代理派生；`schedule_wakeup` 与 `routines`。
- **M5（表面 + 运维）**：ASR / TTS 接入语音前端；冻结前端契约提取与服务接口适配。
- **手工在线门控（永不进 CI，当前均为「未运行（未验证）」）**：DeepSeek 5 项（Chat / ChatStream / Files / TTS / ASR，见 `crates/arbitrate-deepseek/tests/smoke_manual.rs`）与 OpenCode 3 项（目录连通 / 聊天用量 / 网关计费资格，见 `crates/arbitrate-llm/tests/opencode_smoke_manual.rs`，须使用 `--release` 并核对控制台账单来源）。未补齐实测证据前不得声称在线或计费行为已确认。
