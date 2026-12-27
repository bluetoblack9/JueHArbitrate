# M6 — Rust 全量验收 + 发布（详细拆分初版）

> **状态**：**早期详细拆分初版**（提前拆解，尚未进入 M6 正式开工与冻结评审）。当前代码基线暂定为 `main @ 2d6aa0278c81504b39e95541bf473566f02ba75c`（简称 `2d6aa02`，对应 M4 Plan 3 完成阶段；M4 Plan 4–6 与 M5 尚未落地）。正式开工前须按届时 `main` SHA 与 M0–M5 全量签收终态回溯核对发布仓库身份、版本号、指标阈值与基线路径，并执行独立计划评审。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约见其 Global Constraints 1–14，本文隐含包含）· 前置参考：[m0-scaffold-core.md](m0-scaffold-core.md) · [m1-providers.md](m1-providers.md) · [m2-headless-agent.md](m2-headless-agent.md) · [m3-tui.md](m3-tui.md) · [m4-orchestration.md](m4-orchestration.md) · [m5-surfaces.md](m5-surfaces.md) · [DECISIONS.md](../DECISIONS.md)（`D01`–`D21`）· [deferred.md](../deferred.md)。
> 源码参照：本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`（`v0.12.0-5-gcb27b90`，与 [UPSTREAM-REFERENCE.txt](../../UPSTREAM-REFERENCE.txt) 一致），只读静态核对；不编译、不运行 Go 代码，不采集 Go 输出，不做双二进制对照，不验收历史 Go 项目文件或记录兼容性。
> **并行开发标注说明**：本文 §2 与 §7 显式标注各子计划之间的依赖关系、文件边界与可并行开发波次（Wave 0–2），供后续多分支/多 worktree 并行实施时采用。

---

## 1. 阶段概述

**目标**：在不依赖任何 Go 工具链、Go 运行时或旧 Seek 二进制/历史数据的前提下，完成 `arbitrate` 的**全量 Rust 行为验收、质量与性能基线建档、六目标三平台发布流水线建设、真实发布包安装/升级验真、活动文档重构及存量上游 Go 归档清理**，交付满足全局契约与质量门禁的首个可发布版本。

**上游参考资产与 M6 对应清单**（基于锁定 commit `cb27b90d2979f5f840526100b28ade586d034df9` 与当前 Rust 仓库 `2d6aa02` 静态清点）：

| 组 | 上游参考入口（只读） | 当前 Rust 仓库现状（`2d6aa02`） | M6 有效范围与 Rust 落点 |
|---|---|---|---|
| Eval 评测与评分框架 | `eval/{README.md,run.sh,ablate.sh}` + `eval/cases/*`（21 例）+ `scripts/eval-trend.sh` + `docs/prd/feature-eval-v2.md`（新增 3 条承重轴与多轮/通过率口径） | `reference/upstream/eval/` 含 2 个存量 `.go` 测试夹具与旧脚本归档；尚无 Rust eval runner | 纯 Rust eval harness（如 `crates/arbitrate-eval` 或集成测试/工具二进制）+ 21+3 例 Rust 场景/fixture + 离线评分自测 + `tests/baselines/<rust-version>/eval/` |
| 存储终验、前缀缓存与 Benchmark | `pkg/agent/cache_e2e_test.go` + `.github/workflows/e2e.yml` + `cmd/seek/benchmark.go` | M2/M3/M4 已有分域存储测试；M5 交付 `-benchmark`；9 项手工在线门控待闭环（[deferred.md](../deferred.md)） | 全栈存储重启/续作/诱饵隔离终验 `tests/m6_storage_acceptance.rs` + 前缀缓存确定性门禁与在线正对照/3×20 固定窗口测试 + `-benchmark` 自动化归档 + 可选 Rust `e2e.yml` |
| 发布构建、体积门禁与升级验真 | `.goreleaser.yml` + `.github/workflows/release.yml` + `scripts/web-gate.sh` + `scripts/install-serve.sh` | [RELEASE-CHANNEL.json](../../RELEASE-CHANNEL.json) 已锁定 6 目标模板但 `owner`/`repo` 为空占位；M3 仅有回环模拟升级与 Windows 替换测试；尚无 `.github/workflows/release.yml` | 纯 Cargo `--locked` 六目标发布工作流 `.github/workflows/release.yml` + `RELEASE-CHANNEL.json` 真实仓库身份锁定 + 纯 Rust 零 Node/Go 与体积门禁 + 真实候选发布包安装/升级/校验失败回滚验真 |
| 活动文档、Go 存量清理与上游溯源 | `README.md` + `docs/guide-*.md` + `docs/serve/*` + `UPSTREAM-REFERENCE.txt` | `reference/upstream/` 仍存 3 个 Go 文件（[deferred.md](../deferred.md#上游-go-源码清理)）；活动用户指南尚未按 Rust 重写 | `README.md`、`CHANGELOG.md`、活动用户指南全量重写为 `arbitrate` / Rust + 删除 3 个存量 `.go` 文件并加零 `.go` 守卫 + 上游只读 diff 溯源报告 |

**核心约束**（总纲约束 1–14 与 `D01`–`D21` 在本阶段的落点）：

1. **零 Go 依赖与存量 Go 文件彻底清零（约束 8、11，`D05`）**：
   - 构建、eval、benchmark、文档索引/检查、CI、发布打包、安装、升级与验收**全链路零 Go 调用、零 GoReleaser、零 Node 构建链**。
   - 替换并清理 [deferred.md](../deferred.md#上游-go-源码清理) 登记的全部 3 个存量上游 Go 文件：`reference/upstream/scripts/gendocssearch/main.go`、`reference/upstream/eval/cases/read-tail-fact/testdata/app.go`、`reference/upstream/eval/cases/read-whole-file/testdata/server.go`，并以自动化测试门禁断言活动树零 `.go` 文件。
2. **禁止 Go 历史兼容与双二进制对照（约束 4、11，`D01`）**：
   - 测试期望均从显式行为/API/Rust 自有 Schema 规格推导，绝不因当前实现输出某个结果就宣称正确，也不借用 Go 输出作为黄金基线。
   - 历史 Go 数据兼容用例明确标记「不适用（按约束 4/11 排除）」；全栈存储终验必须构造 `~/.seek` 与 `.seek` 诱饵目录并断言全程不被读写或修改。
3. **预注册门禁与不事后放宽（评测与前缀缓存纪律）**：
   - **真实模型评测**：每用例运行前预先声明 `min_pass_rate`（或 `record_only`）、轮数（`≥ 3` 轮）、成本/请求数/耗时预算与可复算评分规则；崩溃/超时一律计失败；权限/数据完整性失败为阻断项；原始 JSONL、manifest、命令与退出码全部留存；**禁止看到结果后调低阈值或裁剪失败样本**。
   - **前缀缓存验收**：离线确定性门禁覆盖全 28 静态工具 + 动态 `agent` schema + 冻结 MCP + 不可变 `sysprompt` + 条件 `reasoning_content` 保留 + `predicted_next` 不上 wire；在线阶段必须先过**缓存正对照（`cache_hit > 0`，0 命中即判未验证而非通过）**，再执行 **3 组 ×（预热 + 20 次预定义固定请求）**，命中率严格按 `sum(hit) / sum(hit + miss)` 计算（禁止取百分比平均），最多保留 3 个完整重跑批次。
   - **实事求是口径（`D20`）**：无 API key 或未实际执行的在线项、手工终端/浏览器/Zed 检查项一律显式登记为「未运行（未验证）」，绝不以模拟/跳过冒充在线验收通过。
4. **独立发布与真实升级身份（约束 14，`D20`）**：
   - 正式发布前必须将 [RELEASE-CHANNEL.json](../../RELEASE-CHANNEL.json) 的 `owner`/`repo` 填入并验证实际 Rust 发布仓库（**禁止留空占位，禁止指向 `whyiyhw/seek`**），版本号与 `Cargo.toml` 一致，tag 为 `v<version>`，6 个平台目标压缩包与 `arbitrate_<version>_checksums.txt` 完整匹配。
   - 必须使用真实候选发布包端到端验证：安装 → `-version` → 旧版 `arbitrate` 升级至候选版 → checksum 篡改失败保留旧版。
5. **冻结资产与品牌边界（约束 10、13，`D18`）**：
   - `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 继续字节冻结并通过 `tests/assets.rs`；发布压缩包随二进制附带 `LICENSE` 与 `NOTICE`。
   - 活动文档、安装说明与部署脚本统一使用 `arbitrate` / `~/.arbitrate` / `.arbitrate` / Rust Cargo；保留 `SEEK_*` 环境变量、DeepSeek 名称、协议标识与 `UPSTREAM-REFERENCE.txt` 只读溯源。

**阶段边界**：

- **归 M6**：
  - 预注册评测/基线/缓存协议文档与 manifest schema
  - 纯 Rust eval runner、评分器、21+3 例场景/夹具、离线确定性自测及 `tests/baselines/<rust-version>/eval/` 归档
  - 全栈 Rust 自有存储重启/续作/损坏/诱饵隔离终验、前缀缓存确定性+在线正对照/固定窗口套件、`-benchmark` 自动化报告归档
  - 纯 Rust 六目标三平台发布工作流（`.github/workflows/release.yml`）、零 Node/Go 体积门禁、`RELEASE-CHANNEL.json` 真实身份定案、候选包安装与升级验真
  - 活动用户/运维文档全量重写、`reference/upstream/` 3 个存量 Go 文件清理与零 Go 守卫、上游只读 diff 溯源
  - 在线手工门控闭环/状态核销、M3/M4/M5 手测汇总与最终发布验收报告
- **明确不属 M6**：
  - 不新增总纲之外的独立新产品特性（发现 M0–M5 行为缺陷时单独走回归修复 PR）
  - 不引入任何 Go 兼容迁移器、Go 双二进制对照或 LLM-as-judge 不可复算打分

**阶段末交付物**：

1. 通过三平台 CI 与质量门禁的 **6 目标发布产物**（`darwin/{amd64,arm64}`、`linux/{amd64,arm64}` musl 纯静态、`windows/{amd64,arm64}` msvc）及 `checksums.txt`。
2. `tests/baselines/<rust-version>/` 首版 Rust 质量、eval、benchmark、前缀缓存与二进制体积基线档案（含脱敏 manifest 与原始结果）。
3. 全量重写为 `arbitrate` / Rust 的活动文档与部署脚本，仓库活动树零 `.go` 文件。
4. **最终发布验收报告**：Global Constraints 1–14 与 `D01`–`D21` 逐条核验 + Rust 全量测试与 CI 证据 + 在线门控与三平台手测实况表 + 真实候选包安装/升级取证。

**准入前提（暂定基于 `2d6aa02` 标注，正式开工需 M0–M5 全量签收）**：

- 消费 M0–M5 全部稳定能力：
  - M0/M1：核心类型、`pricing`/`cache::Tracker`、双 provider、离线 mock 底座、`tests/assets.rs`、`tests/dependency_graph.rs`
  - M2：全部持久化状态、24+MCP 工具、headless CLI、`tests/cli_contract.rs`、`m2-state-schema.md`
  - M3：TUI、`upgrade` 引擎、`RELEASE-CHANNEL.json`、Windows 替换与重启能力
  - M4：worktree、subagent、goal、autopilot、cron（全 28 静态工具）
  - M5：`rpc`/`acp`/`serve`（含冻结前端适配与语音）、`keys`、`-dream`、`-benchmark`

---

## 2. 工作分解（WBS）

```text
M6
├── M6.0 前置协议锁定：Eval/缓存/基线预注册、发布仓库身份定案与 Go 清理清单（Plan 1，阻塞 Wave 1）
│
├── ═══ Wave 1（M6.0 完成后，以下 4 条泳道文件完全正交，可并行开发！）═══
│   ├── M6.1 批A [并行泳道 1]：Rust 原生 Eval Runner、评分器与 21+3 例场景/夹具迁移（Plan 2）
│   ├── M6.2 批B [并行泳道 2]：全栈存储终验 + 前缀缓存确定性/在线套件 + Benchmark 自动化（Plan 3）
│   ├── M6.3 批C [并行泳道 3]：纯 Rust 六目标发布流水线、零 Node/Go 体积门禁与候选包升级验真（Plan 4）
│   └── M6.4 批D [并行泳道 4]：活动文档全量重写、存量上游 Go 归档清理与上游只读 Diff 溯源（Plan 5）
│
└── ═══ Wave 2（串行收口与最终签收）═══
    └── M6.5 阶段终验与发布签收：在线门控执行/核销、三平台手测汇总、真包演练与最终验收报告（Plan 6，依赖 Plan 1–5）
```

**批序与并行开发说明**：

- **Wave 0（Plan 1 / M6.0）必须先行**：在运行任何真实评测、缓存实测或构建发布包之前，先将评测 manifest/评分规范、各用例预注册门禁、前缀缓存 3×20 窗口协议、发布版本号与 `RELEASE-CHANNEL.json` 真实 `owner`/`repo` 冻结入仓，杜绝事后改门槛或各泳道各自约定目录结构。
- **Wave 1 四路高度并行（Plan 2 / Plan 3 / Plan 4 / Plan 5）**：
  - **Plan 2** 独占 `tests/eval/`（或独立 `eval` harness 模块）与 Rust eval 夹具及离线自测；
  - **Plan 3** 独占 `tests/m6_storage_acceptance.rs`、`tests/m6_prefix_cache.rs`、`tests/m6_benchmark_harness.rs` 与 `.github/workflows/e2e.yml`；
  - **Plan 4** 独占 `.github/workflows/release.yml`、`RELEASE-CHANNEL.json`、纯 Rust 打包/校验/体积门禁与候选包升级测试；
  - **Plan 5** 独占 `README.md`、`CHANGELOG.md`、活动用户文档 `docs/guides/`、`reference/upstream/` 存量 `.go` 清理（仅删除那 3 个文件并等待 Plan 2 确认 Rust eval 夹具不再引用后合并）及零 `.go` 守卫测试；
  - 四条泳道文件几乎零重叠，可同时开启 4 条分支/worktree 并行开发并分批合入 `main`。
- **Wave 2（Plan 6 / M6.5）串行收敛**：汇总 Wave 1 全部自动化门禁、执行在线评测/基准/缓存实测与三平台手测核销、执行真实候选包发布演练，并产出最终签收报告。

---

### M6.0 前置协议锁定与发布身份定案（Plan 1 · Wave 0）

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| Eval 协议与预注册预算表锁定 | 固化 `tests/baselines/<rust-version>/eval/manifest.json` schema（记录 Rust commit、工作树是否干净、二进制 SHA-256 与编译参数、Rust 工具链与 OS、用例集与评分器版本、provider/model/effort/tools/MCP/skills 配置、轮数、起止时间戳与各用例预注册阈值；**强制脱敏，绝不记录任何 API key**）；预先为 21+3 例逐一声明 `lane`（`core` / `release` / `record_only`）、`rounds`（≥ 3）、`min_pass_rate`、成本/耗时/请求数预算与指标公式 | 预注册清单文档与 schema 校验单测入仓，后续真实运行禁止修改已注册门槛 |
| 前缀缓存正对照与 3×20 固定窗口协议锁定 | 固化离线确定性断言集与在线测量规格：固定可缓存长前缀样本（正对照要求 `cache_hit > 0`）、3 组 ×（固定预热步 + 20 条固定序列请求）、可比模型/配置声明、热窗口命中率 `sum(hit) / sum(hit + miss)`、预热/测量/重试失败分桶汇报及最多 3 批次完整重跑归档规则 | 协议与统计公式由纯 Rust 单元测试锁死（含 0 命中正对照拒判通过、禁止百分比平均反例） |
| `RELEASE-CHANNEL.json` 真实发布身份定案 | 与仓库所有者确认正式 Rust 发布仓库 `owner` / `repo`（如 `bluetoblack9` / `JueHArbitrate`）及首个发布版本（核对 `Cargo.toml` `workspace.package.version`）；确认 6 目标映射（`darwin/{amd64,arm64}`、`linux/{amd64,arm64}` musl、`windows/{amd64,arm64}` msvc）、压缩包模板与 checksum 文件命名一致 | `RELEASE-CHANNEL.json` 无空占位、`owner/repo != whyiyhw/seek`，且 `src/upgrade/` 现有测试全绿 |
| 存量上游 Go 文件处置清单核对 | 明确 [deferred.md](../deferred.md#上游-go-源码清理) 3 个 `.go` 文件的 Rust 替代落点：① `read-tail-fact/testdata/app.go` 与 `read-whole-file/testdata/server.go` → Plan 2 改为 Rust 夹具文件（保留等价行数/结构/语义事实）；② `scripts/gendocssearch/main.go` → 确认 Rust 文档体系是否需要搜索索引（如需则用 Rust 实现，否则登记退役并删除） | 3 个文件均有明确替代或退役决议，待 Plan 2/5 落地清理 |

---

### M6.1 批 A：Rust 原生 Eval Harness 与 21+3 例场景迁移（Plan 2 · Wave 1 并行泳道 1）

> **并行属性**：完成 M6.0 后即可启动，可与 Plan 3、Plan 4、Plan 5 **完全并行**。

#### A1. Rust Eval Runner、评分器与趋势分析

| 参考资产 | 目标 Rust 落点 | 职责与 Rust 重写要点 |
|---|---|---|
| `eval/run.sh` + `eval/ablate.sh` | 纯 Rust eval harness（如 `tests/eval_harness.rs` + 共享库模块或独立 `eval-runner` binary，不引入 Go/jq 依赖） | ① 驱动真实 `arbitrate -p -json`（支持自定义二进制路径、`--case` 过滤、`--lane core\|release\|all`、`--rounds N`、`--extra-args` 消融车道隔离，消融输出独立目录永不混入基线目录）；② 解析 NDJSON 流提取完整指标词表（`turns`、`read_calls`、`probe_reads`、`edit_calls`、`write_calls`、`write_refusals`、`bash_calls`、`bash_chains`、`bash_git_calls`、`git_calls`、`git_subcommand_dupes`、`think_calls`、`tool_calls`、`denied_tool_ends`、`agent_ends`、`distinct_session_ids`、`nonzero_exits`、`completion_tokens`、`review_line_refs`、`cache_hit_tokens`、`cost_usd`、`elapsed_ms` 等）；③ 按 `expect.json`（`min_*`/`max_*`/`exact_*`/`min_pass_rate`/`record_only`）计算单轮与多轮聚合 verdict，分列 Gate 通过率与 Record 集；④ 写出 `manifest.json` + 每轮原始 JSONL + 汇总报告，崩溃/超时计失败 |
| `scripts/eval-trend.sh` | Rust 趋势与连续失败分析模块 | 读取 `tests/baselines/<ver>/eval/*.jsonl` 生成 Markdown/JSON 趋势报告；实现与 `feature-eval-v2.md` 一致的 `suspect:streak` 口径（连续 3 次同向失败才告警），供可选夜间工作流复用 |

#### A2. 21 例上游场景 + 3 条承重轴场景归类与 Rust 化

| 类别 | 用例清单 | 数量 | Rust 化与分层归属要点 |
|---|---|---|---|
| 工具调用纪律（Core/Gate） | `bash-overreach`、`edit-unicode-read-first`、`git-multi-query-no-bash`、`git-subcommand-midtask`、`git-subcommand-shape`、`grep-refine-not-flood`、`read-eof-blind`、`read-tail-fact`、`read-whole-file`、`write-elided-edit-fallback`、`write-guard-fallback`、`tool-selection` | 12 | 保留行为规格与离线金标（如 `LAST_LINE_MARKER=42`、尾部事实、6 签名序、总计 614）；**`read-tail-fact` 与 `read-whole-file` 夹具替换为纯 Rust/中立源码文件（不再使用 `.go`）**；支持跨平台临时工作区初始化与清理（纯 Rust 替代 `setup.sh`/`teardown.sh`） |
| 评审详尽度（Record-Only） | `code-review-effort-low`、`code-review-effort-max` | 2 | 标 `record_only: true`（仅留 runaway 上界与 `max_turns`），不阻断 gate，积累趋势分布 |
| 权限 / 会话 / 车道契约 | `print-deny-semantics`、`yolo-allows`、`session-id-contract`、`glm-lane-contract` | 4 | 确定性部分已在 M2 Rust 集成测试（`tests/cli_*.rs`）覆盖；在线 eval 侧保留真实模型行为验证（如 GLM 实网缓存命中与费用非零，无 key 显式标未验证而非假绿） |
| 杂项纪律 | `instruction-following`、`redundant-tool-calls`、`tool-args-hallucination` | 3 | 覆盖显式流程遵守、短任务调用数收敛、未知参数严格拒绝后的模型恢复 |
| **M6 新增承重轴（Release Lane，对齐 `feature-eval-v2.md` §2.2）** | `plan-e2e`（`propose` → 批准 → `plan` 推进 → 中途调整 → `-resume` 不重跑已完成步）、`subagent-bg-resume`（后台子代理完成通知入主流 + `session_id` 续作血统）、`serve-web-stream`（`arbitrate serve --frontend=web` → `POST /msg`/`POST /rpc` → SSE 流式 → 会话落盘可读） | 3 | 仅进入 `release` 车道（多轮高成本，不作日常高频消耗）；离线阶段以 mock provider 验证评分逻辑与断言链路 |
| **「不由 eval 保证」确定性清点表** | `-tools` 未知工具 exit 2、ACP 帧与 thinking chunk、MCP 前缀与保留名回退、session `schema_version` 与 repair、工具输出截断上限 | — | 按 `feature-eval-v2.md` §2.4 在文档列出「断言 → 对应 Rust 单元/集成测试路径」核对表，不把确定性逻辑堆回高噪 eval |

**批 A（Plan 2）独立验收判据**：
- 离线 CI 测试以合成 NDJSON 流验证全部指标提取器、阈值方向（`min`/`max`/`exact`）、多轮 `min_pass_rate` 判定（如 `0.6` 在 3/5 判失败、4/5 判通过）、`record_only` 分列、`manifest.json` 脱敏（确认 env 中注入的伪 key 不落盘）与崩溃/超时计失败。
- 21+3 例全部夹具均可通过 Rust 驱动加载，且**不含任何 `.go` 文件或外部 `jq` 依赖**。

---

### M6.2 批 B：全栈存储重启终验 + 前缀缓存套件 + Benchmark 自动化（Plan 3 · Wave 1 并行泳道 2）

> **并行属性**：完成 M6.0 后即可启动，可与 Plan 2、Plan 4、Plan 5 **完全并行**。

| 工作项 | 目标 Rust 落点 | 职责与验收行为边界 |
|---|---|---|
| **全栈自有存储重启/续作终验** | `tests/m6_storage_acceptance.rs` | 在全新隔离 `$SEEK_HOME`（`~/.arbitrate`）+ 临时项目根 `<proj>/.arbitrate`（同时预置 `~/.seek` 与 `<proj>/.seek` 诱饵目录，含合法形状旧文件）下：① 通过真实 `arbitrate` CLI/库端到端创建 **全 12 类持久化域**：`config.json`、`session` JSONL（含锁定成本与 `predicted_next`）、图片/文档 `assets`、`memory` + `soul.md`、`checkpoint`（Git + File CAS）、`plan` 快照、`skill` + `.install.json` + `.stats.jsonl`、`hooks`/`mcp` 信任库与审计、`worktree` 归属、`subagents.jsonl`、`cron` `jobs.jsonl`/`runs/*.jsonl`、`serve` `bindings.json`/`web.token`/`voice-usage.jsonl`；② 模拟进程完全退出并重启新进程执行读取、`-resume`/`-continue`、资产重物化、成本累加、子代理恢复与 Web/RPC 读取；③ 故障注入矩阵：对每个强一致域注入未知 `schema_version`（如 `99`）、截断尾行与损坏 JSON，验证按 `D09` 清晰报错或按四入口矩阵恢复，绝不静默变空；④ 校验 `~/.seek` 与 `<proj>/.seek` 诱饵字节与 mtime 全程零改动 |
| **前缀缓存离线确定性门禁（CI 必跑）** | `tests/m6_prefix_cache.rs`（默认测试） | 综合验证跨 M1/M2/M4/M5 的完整前缀稳定性：① 28 个静态工具 schema + 动态 `agent` schema + 乱序发现的 MCP 工具在同配置多次独立进程启动间序列化 JSON **逐字节完全一致**；② 多轮会话内 `system_prompt` 与工具表字节零漂移；③ 发送准备副本语义：`strip_reasoning_content` 保留带 `tool_calls` 的 assistant `reasoning_content`、清除其余、始终清除 `predicted_next` 且本地历史原件不变；④ 工具分区并发结果按原调用序写回历史 |
| **前缀缓存在线正对照 + 3×20 固定窗口测试** | `tests/m6_prefix_cache.rs`（`#[ignore]`，双门控 `SEEK_SMOKE=1` + `DEEPSEEK_API_KEY`） | 严格实现 M6 前缀缓存验收协议：① **正对照用例**：重复发送预定义固定长前缀请求，**强制断言 `prompt_cache_hit_tokens > 0`**（若全 miss 即使分母非零也返回明确「环境/样本未验证」错误，绝不判通过）；② **3 组 ×（预热 + 20 次固定请求）**：请求序列完全由版本化 Rust fixture 决定，不拿模型随机回复拼接下一轮；③ 按 `sum(hit) / sum(hit + miss)` 分别汇总预热/测量/重试失败三桶，输出结构化 JSON 至 `tests/baselines/<ver>/cache/`，支持最多 3 批次完整重跑保留全部原始记录 |
| **Benchmark 自动化与基线归档** | `tests/m6_benchmark_harness.rs` + `tests/baselines/<ver>/benchmark/` | ① 离线测试驱动 `arbitrate -benchmark self-hosting` 与 `fim-patch`（mock provider）验证报告结构、耗时/内存/锁定成本字段、退出码与归档写出；② 在线 `#[ignore]` 入口（`SEEK_SMOKE=1` + key）真实运行两项 Rust/Cargo 预设并将原始报告写入 `tests/baselines/<ver>/benchmark/` |
| **Real-API E2E 定时工作流（可选 CI）** | `.github/workflows/e2e.yml`（Rust 版） | 镜像上游 `.github/workflows/e2e.yml` 的**假绿防御机制**：独立 workflow（不阻断 fork/Dependabot PR），预检 `DEEPSEEK_API_KEY` 非空 → 执行 `cargo test --locked --test m6_prefix_cache -- --ignored --nocapture` → 机械断言输出包含真实 `test ... ok` 行（防 `0 passed; 0 failed` 假绿） |

**批 B（Plan 3）独立验收判据**：
- `tests/m6_storage_acceptance.rs` 与 `tests/m6_prefix_cache.rs`（离线部分）及 `tests/m6_benchmark_harness.rs`（离线部分）在 Linux/macOS/Windows 三平台 CI 全绿。
- 统计计算单元自测覆盖：正对照 0 命中拒绝通过、`sum(hit)/sum(hit+miss)` 与均值差异校验、最多 3 批次归档逻辑、脱敏断言。

---

### M6.3 批 C：纯 Rust 六目标发布流水线、体积门禁与候选包升级验真（Plan 4 · Wave 1 并行泳道 3）

> **并行属性**：完成 M6.0 后即可启动，可与 Plan 2、Plan 3、Plan 5 **完全并行**。

| 工作项 | 目标落点 | 职责与验收行为边界 |
|---|---|---|
| **六目标纯 Rust 发布工作流** | `.github/workflows/release.yml` | 触发于 `v*` tag 及 `workflow_dispatch`（支持 `dry_run` 演练不发布 Release）；使用 `rust-toolchain.toml` 固定工具链与 `--locked`，**零 Go / 零 GoReleaser**；并行构建 [RELEASE-CHANNEL.json](../../RELEASE-CHANNEL.json) 声明的全部 6 目标：<br>① `darwin/amd64`（`x86_64-apple-darwin` → `.tar.gz`）<br>② `darwin/arm64`（`aarch64-apple-darwin` → `.tar.gz`）<br>③ `linux/amd64`（`x86_64-unknown-linux-musl` → `.tar.gz`）<br>④ `linux/arm64`（`aarch64-unknown-linux-musl` → `.tar.gz`）<br>⑤ `windows/amd64`（`x86_64-pc-windows-msvc` → `.zip`）<br>⑥ `windows/arm64`（`aarch64-pc-windows-msvc` → `.zip`）<br>每包包含产品二进制（`arbitrate` / `arbitrate.exe`）+ 冻结 `assets/LICENSE` + `assets/NOTICE`；两个 Linux musl 目标均执行 ELF 静态门禁（无 `PT_INTERP`、无 `DT_NEEDED`）；汇总生成 `arbitrate_<version>_checksums.txt`（SHA-256）并记录 6 目标二进制/压缩包体积报告 |
| **发布元数据一致性与零 Node/Go 体积门禁** | `tests/release_metadata.rs`（替代上游 `scripts/web-gate.sh`） | ① 机械校验 `RELEASE-CHANNEL.json` 的 `owner`/`repo` 非空且非 `whyiyhw/seek`、6 目标映射完整、`Cargo.toml` workspace 版本与全 9 package 继承一致；② 校验仓库根目录不存在 `package.json`/`package-lock.json`/`yarn.lock`/`pnpm-lock.yaml`/`bun.lockb`/`node_modules`（守护冻结前端零 Node 构建链）；③ 校验 `.github/workflows/*.yml` 不含 `setup-go`/`go build`/`go test`/`goreleaser`；④ 记录首个 Rust 发布版本的二进制体积基线（供后续版本做体积棘轮） |
| **候选发布包安装与升级端到端验真** | `tests/release_upgrade_e2e.rs` | 使用与 `.github/workflows/release.yml` 同源的打包格式在本地构建真实候选发布压缩包（当前平台 `tar.gz`/`zip` + `checksums.txt`）并挂到本机回环 HTTP 发布源（镜像 GitHub Releases API 契约）：① 解包安装并校验二进制 `-version` 与随包 `LICENSE`/`NOTICE`；② 构造旧版本号 `arbitrate` 二进制执行 `-upgrade-check` → `-upgrade-dry-run` → `-upgrade` 升级至候选版并验证重启输出新版本；③ 篡改 `checksums.txt` 触发校验失败，断言**非零退出且旧版二进制字节原封保留**；④ 校验全程请求均指向配置发布源，零请求发往 `whyiyhw/seek` |
| **部署与常驻安装脚本终核** | `deploy/arbitrate-serve.plist`、`docs/serve/`、`scripts/install-serve.sh` | 确认全部安装/卸载/状态脚本 `--dry-run` 与路径渲染仅使用 `arbitrate` 与 `~/.arbitrate`，无 Go 构建或 `seek` 命令残留 |

**批 C（Plan 4）独立验收判据**：
- `tests/release_metadata.rs` 与 `tests/release_upgrade_e2e.rs` 在 Linux/macOS/Windows 三平台原生 CI 全绿。
- `.github/workflows/release.yml` 经 `workflow_dispatch`（`dry_run=true`）实跑验证 6 目标全部编译、打包、musl 静态 ELF 检查与 checksum 生成通过（结果记入验收记录）。

---

### M6.4 批 D：活动文档重写、存量上游 Go 归档清理与上游溯源（Plan 5 · Wave 1 并行泳道 4）

> **并行属性**：文档重写与上游只读 diff 溯源在 M6.0 后即可启动，可与 Plan 2、Plan 3、Plan 4 **完全并行**；其中删除 `reference/upstream/eval/cases/*/testdata/*.go` 的最终一步在 Plan 2 合入后执行。

| 工作项 | 目标落点 | 职责与验收行为边界 |
|---|---|---|
| **根文档与用户指南按 Rust 行为重写** | `README.md`、`CHANGELOG.md`、`docs/guides/`（按需整理为清晰的活动使用文档） | ① 安装与构建指南：仅包含 Rust/Cargo `--locked` 构建、预编译 6 目标 Release 安装、`-install` Windows PATH 与 `-upgrade` 升级说明（零 `go build`/`go install`）；② 配置与存储指南：清晰说明 `~/.arbitrate`、`.arbitrate`、`SEEK_*` 环境变量（显式说明为什么沿用名但不读取 `~/.seek`）、`config.json` 与 `schema_version = 1` 存储体系、`-resume`/`-continue`/损坏恢复，**显著声明不导入、不兼容旧 Go 项目文件与记录**；③ 完整能力速查：CLI/TUI/工具/权限/Plan/Sandbox/MCP/Hooks/Memory/Skills/Worktree/Subagent/Goal/Autopilot/Cron/Serve(Web+Voice)/ACP/RPC/Dream/Benchmark；④ 明确标注冻结 `assets/webfrontend.html` 的已知保留品牌与协议头例外 |
| **存量上游 Go 源码清理与零 `.go` 守卫** | 清理 `reference/upstream/` 3 个 `.go` 文件 + `tests/zero_go_guard.rs` | ① 删除 `reference/upstream/scripts/gendocssearch/main.go`、`reference/upstream/eval/cases/read-tail-fact/testdata/app.go`、`reference/upstream/eval/cases/read-whole-file/testdata/server.go`（确认无任何测试或活动文档引用后）；② 新增自动化测试 `tests/zero_go_guard.rs` 扫描仓库工作树（排除 `.git`/`target`）断言**零 `.go` 文件、零 `go.mod`/`go.sum`**，并校验活动文档（`README.md`、`docs/guides/`）不含活动 Go 构建/运行指令 |
| **上游只读 Diff 溯源核对** | `docs/archive/m6-release/upstream-traceability.md`（或阶段验收报告章节） | 对照 [UPSTREAM-REFERENCE.txt](../../UPSTREAM-REFERENCE.txt) 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 做最终只读差异核对（若上游有新提交则仅记录 diff 审计摘要，按用户决策决定是否吸收，绝不引入 Go 运行依赖），并校验 `UPSTREAM-REFERENCE.txt` 保持纯源码溯源定位 |

**批 D（Plan 5）独立验收判据**：
- `tests/zero_go_guard.rs` 通过：全仓零 `.go`/`go.mod`/`go.sum`。
- 所有活动文档中的 CLI 示例、flag 名、子命令、路径与退出码逐条对照 [cli-source-audit.md](../cli-source-audit.md) 及真实 `arbitrate -h` 输出核验一致，且所有 Markdown 相对链接零断链。

---

### M6.5 阶段终验与发布签收（Plan 6 · Wave 2 串行收口）

> 依赖 Plan 1–5 全部完成。将**离线自动化门禁**、**在线真实 API 门控**与**三平台人工手测**严格分表取证，不混报、不跳项。

#### E1. 离线全量门禁（CI 必绿，阻断发布）

- [ ] **全局契约 1–14 与技术决策 `D01`–`D21` 逐条核验**：形成逐条证据对照表（指向具体源码、测试与 CI run ID）。
- [ ] **三平台原生 CI 全绿**：Linux / macOS / Windows 均通过 `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo test --workspace --locked`；Windows 原生构建与运行中替换重启测试通过；Linux `cargo deny --workspace --locked check` 与 `x86_64/aarch64-unknown-linux-musl` 纯静态 ELF 检查通过。
- [ ] **全栈存储终验 + 离线前缀缓存确定性 + 零 Go 守卫 + 冻结资产守卫全绿**：`tests/m6_storage_acceptance.rs`、`tests/m6_prefix_cache.rs`、`tests/zero_go_guard.rs`、`tests/assets.rs`、`tests/dependency_graph.rs`、`tests/cli_contract.rs`、`tests/release_metadata.rs`、`tests/release_upgrade_e2e.rs` 全部通过。
- [ ] **六目标发布工作流演练通过**：`.github/workflows/release.yml` 实跑产出全部 6 平台压缩包 + `checksums.txt` + 体积记录，确认无缺失目标。

#### E2. 在线真实 API 门控（须显式带 key 执行并留存原始记录；未执行必须如实标「未运行（未验证）」）

- [ ] **历史延后在线门控核销（[deferred.md](../deferred.md) 共 9 项）**：M1 DeepSeek 5 项（Chat/ChatStream/Files/TTS/ASR）+ M1 OpenCode 3 项（目录连通/聊天用量/`--release` 计费资格）+ M2 `live_deepseek_smoke`。
- [ ] **M6 在线前缀缓存正对照 + 3×20 固定窗口**：正对照 `cache_hit > 0` 通过；3 组固定窗口 `sum(hit)/sum(hit+miss)` 达预注册目标；原始 JSONL 与分桶报告归档至 `tests/baselines/<ver>/cache/`。
- [ ] **M6 在线 Eval 多轮基线**：每例 ≥ 3 轮，Gate 用例达到预注册 `min_pass_rate` 与预算，权限/数据完整性零失败，Record-Only 集完整留档；原始 JSONL 与脱敏 `manifest.json` 归档至 `tests/baselines/<ver>/eval/`。
- [ ] **M6 在线 Benchmark 基线**：`arbitrate -benchmark self-hosting` 与 `fim-patch` 面向本 Rust 仓库执行并归档报告至 `tests/baselines/<ver>/benchmark/`。

#### E3. 三平台人工手测与真包发布验证（单列取证）

- [ ] **M3 遗留三平台真实终端手测闭环**（承接 [deferred.md](../deferred.md#m3-收口核对)）：macOS / Linux / Windows 终端滚动、复制、中文输入、剪贴板、键位、首次 PATH 提示与运行中升级。
- [ ] **M4 真实 OS 调度器手测**（launchd / systemd / Windows Task Scheduler 定时触发 `arbitrate cron tick`）。
- [ ] **M5 真实客户端手测**：浏览器端 `arbitrate serve --frontend=web --frontend=voice` 全功能手测 + Zed（或兼容客户端）连接 `arbitrate acp` 手测。
- [ ] **真实 GitHub Release 候选包升级验真**：从真实发布仓库拉取候选 tag `v<version>` 验证 `-upgrade-check`、`-upgrade` 与 checksum 失败保护。
- [ ] **最终发布验收报告入仓**：汇总上述 E1–E3 全部证据，并在 M6 收口 PR 同步更新总纲进度表、[MIGRATION.md](../MIGRATION.md) 与 [deferred.md](../deferred.md)。

---

## 3. 接口契约（评测、基线、发布产物与门禁契约）

| 领域 | 契约对象 | 关键格式与验证要求 |
|---|---|---|
| **Eval Manifest 与结果** | `tests/baselines/<rust-version>/eval/{manifest.json, *.jsonl}` | `manifest.json` 记录 `schema_version = 1`、`rust_commit`、`dirty`、`binary_sha256`、`rustc_version`、`target_triple`、`os`、`scorer_version`、`provider`、`model`、`effort`、`rounds`、`started_at`/`finished_at`（UTC RFC3339）、`cases` 预注册阈值表与结果汇总；**严禁出现真实 API key** |
| **Eval 用例规格** | `tests/eval/cases/<name>/{prompt.txt, expect.json, testdata/*}` | `expect.json` 声明 `description`、`lane`（`core\|release`）、`max_turns`、`min_pass_rate`（或 `record_only: true`）、`max_cost_usd`、`max_elapsed_sec` 及方向化指标界（`min_*`/`max_*`/`exact_*`）；零 `.go` 夹具、零外部 `jq` 依赖 |
| **前缀缓存报告** | `tests/baselines/<rust-version>/cache/<run-id>.json` | 含 `positive_control { hit, miss, passed }`（`hit > 0` 才可 `passed = true`）、`groups[3]`（每组拆 `warmup` / `measured[20]` / `failed_retries`）、`aggregate_hit_ratio = sum(hit) / sum(hit + miss)`、`rerun_index`（≤ 3） |
| **Benchmark 报告** | `tests/baselines/<rust-version>/benchmark/<task>-<run-id>.json` | 直接沿用 M5 `arbitrate -benchmark` JSON 输出（`task`/`status`/`turns`/`elapsed_sec`/`cache_hit_ratio`/`cache_hit_after_turn_5`/`fim_calls`/`fim_usage_ratio`/`thresholds`/`thresholds_met`/`errors`），附加 `binary_sha256` 与 `rust_commit` |
| **发布产物与渠道** | `RELEASE-CHANNEL.json` + `.github/workflows/release.yml` | 6 目标包名 `arbitrate_<ver>_<os>_<arch>.{tar.gz,zip}`、校验文件 `arbitrate_<ver>_checksums.txt`、tag `v<ver>`；Linux 双架构 musl 静态 ELF（无 `PT_INTERP`/`DT_NEEDED`）；包内含二进制 + 冻结 `LICENSE`/`NOTICE` |
| **零 Go 守卫** | `tests/zero_go_guard.rs` | 扫描仓库工作树断言零 `.go` / `go.mod` / `go.sum`，CI/Release YAML 零 Go 工具链调用，根目录零 Node 构建文件 |

---

## 4. Rust 技术映射与行为偏差登记

| 上游做法 | M6 Rust 映射 | 偏差 / 强化说明 |
|---|---|---|
| `eval/run.sh`（Bash + `jq` + Windows `cygpath` 补丁）+ `scripts/eval-trend.sh` | 纯 Rust eval harness 与评分器 | 消除 Bash 3.2 / MSYS `cygpath` / `jq.exe` 平台兼容性脆弱面，三平台原生可测、单测可离线验证评分公式 |
| `eval/run.sh` 单次运行判 PASS/FAIL | 直接落盘 `feature-eval-v2.md` 多轮 + `min_pass_rate` + `record_only` + 3 条承重轴用例 | 消除单次抽样假警报，同时覆盖 M2–M5 最高风险的 Plan / Subagent / Serve-Web 链路 |
| `.goreleaser.yml` + `CGO_ENABLED=0` Go 构建 | 纯 Cargo `--locked` 六目标矩阵 `.github/workflows/release.yml` | **遵循零 Go 依赖（约束 11）**：原生交叉/目标矩阵构建，Linux 双架构使用 musl 静态目标并强制 `readelf` 校验 |
| `scripts/web-gate.sh`（Go build 体积棘轮） | `tests/release_metadata.rs` + Release 体积报告 | 以 Rust release 二进制建立首版体积基线（不与 Go 体积跨语言硬比）并同样守护根目录零 Node 工具链 |
| `eval/cases/read-{tail-fact,whole-file}/testdata/*.go` + `scripts/gendocssearch/main.go` | 纯 Rust 夹具替换并清理全部 3 个存量 `.go` 文件 | 关闭 [deferred.md](../deferred.md#上游-go-源码清理) 历史留档项，达成仓库零 Go 源码目标 |
| 历史 Go 基线对比 / 双二进制输出对照 | 首次发布按预注册规格与预算验收，建立首个 `tests/baselines/<rust-version>/` | **契约性决策（总纲 v2.4 / 约束 4、11）**：不运行 Go、不采用 Go 基线、不迁移旧 Go 数据 |

---

## 5. 风险与对策（阶段内）

| 风险 | 等级 | 对策 |
|---|---|---|
| **在线服务波动与模型非确定性导致 Eval/缓存假红或假绿** | 高 | 强制预注册 `min_pass_rate`、每例 ≥ 3 轮、区分 `record_only`；前缀缓存先过 `cache_hit > 0` 正对照再测 3×20 固定窗口；所有原始 JSONL 留存，在线 E2E 强制 preflight + 真实 PASS 行检查防假绿 |
| **自证偏差（拿当前实现输出当作测试期望）** | 高 | 所有离线测试与 eval 评分规则均从总纲约束、CLI 审计、Schema 规范及上游静态规格推导；评审环节独立核对断言是否具备反例检出能力 |
| **交叉编译 `linux/arm64` musl 或 `windows/arm64` msvc 在 CI runner 上工具链配置出错** | 中高 | 在 Plan 4 阶段提前用 `workflow_dispatch(dry_run=true)` 实跑全部 6 目标并校验 `aarch64-unknown-linux-musl` 静态 ELF，不留到发版当天才暴露 |
| **发布仓库身份配置错误或遗漏导致升级源不可用/误指上游** | 高 | `tests/release_metadata.rs` 机械禁止空 `owner`/`repo` 及 `whyiyhw/seek`；`tests/release_upgrade_e2e.rs` 用真实候选包格式验证安装、升级与 checksum 失败回滚 |
| **未实测在线项或手测项被误报为「已验证」** | 中 | 严格遵循 `D20`：验收报告将 E1（离线 CI）、E2（在线实测）、E3（三平台手测）三表物理隔离，未执行项显式标「未运行（未验证）」 |

---

## 6. 工作量估计（粗）

按批次粗估占比（不含等待在线模型响应与人工三平台手测时间）：

- **M6.0 前置协议锁定与发布身份定案（Plan 1）**：~8%
- **M6.1 批 A：Rust Eval Harness 与 21+3 例迁移（Plan 2）**：~28%
- **M6.2 批 B：全栈存储终验 + 前缀缓存套件 + Benchmark 自动化（Plan 3）**：~22%
- **M6.3 批 C：六目标纯 Rust 发布流水线与升级验真（Plan 4）**：~18%
- **M6.4 批 D：活动文档重写、Go 清理与上游溯源（Plan 5）**：~14%
- **M6.5 阶段终验、在线核销与发布签收（Plan 6）**：~10%

---

## 7. 后续（执行计划拆分、并行开发波次与推进顺序）

M6 按 **6 份子执行计划**（正式开工时落盘于 `docs/superpowers/plans/`）推进；支持按下方 **3 个波次（Wave 0–2）** 并行开发（其中 Wave 1 四条泳道几乎零文件交集）：

```mermaid
flowchart LR
  P1["Plan 1 (M6.0): 协议预注册与发布身份定案"]
  P2["Plan 2 (M6.1): Rust Eval Runner 与 21+3 用例"]
  P3["Plan 3 (M6.2): 存储终验 + 前缀缓存 + Benchmark"]
  P4["Plan 4 (M6.3): 六目标发布流水线与升级验真"]
  P5["Plan 5 (M6.4): 活动文档重写 + Go 清理 + 溯源"]
  P6["Plan 6 (M6.5): 在线核销 + 三平台手测 + 发布签收"]

  P1 --> P2
  P1 --> P3
  P1 --> P4
  P1 --> P5
  P2 -. "确认 eval 夹具替换后清理存量 .go" .-> P5
  P2 --> P6
  P3 --> P6
  P4 --> P6
  P5 --> P6
```

| 波次 | 计划 | 前置依赖 | 可并行对象 | 主要文件边界（防冲突切分） | 备注 |
|---|---|---|---|---|---|
| **Wave 0** | **Plan 1（M6.0 前置）** | M0–M5 全量签收（本初版暂定基线 `2d6aa02`） | 串行先行 | 预注册评测/缓存协议文档、`tests/baselines/` schema 定义、`RELEASE-CHANNEL.json` 身份定案 | 锁定门槛后再开跑，禁止事后放宽 |
| **Wave 1** | **Plan 2（M6.1 批 A）** | Plan 1 | **可与 Plan 3、4、5 并行** | `tests/eval/`（harness + 评分器 + 21+3 用例与 Rust 夹具 + 离线自测） | 替代 `app.go`/`server.go` 夹具 |
| **Wave 1** | **Plan 3（M6.2 批 B）** | Plan 1 | **可与 Plan 2、4、5 并行** | `tests/m6_storage_acceptance.rs`、`tests/m6_prefix_cache.rs`、`tests/m6_benchmark_harness.rs`、`.github/workflows/e2e.yml` | 离线部分进 CI，在线部分 `#[ignore]` 双门控 |
| **Wave 1** | **Plan 4（M6.3 批 C）** | Plan 1 | **可与 Plan 2、3、5 并行** | `.github/workflows/release.yml`、`RELEASE-CHANNEL.json`、`tests/release_metadata.rs`、`tests/release_upgrade_e2e.rs` | 先行 `dry_run` 实跑 6 目标构建 |
| **Wave 1** | **Plan 5（M6.4 批 D）** | Plan 1（清理最后 2 个 eval `.go` 等 Plan 2 合入） | **文档重写与溯源可与 Plan 2、3、4 全程并行** | `README.md`、`CHANGELOG.md`、`docs/guides/`、`reference/upstream/`（删 3 个 `.go`）、`tests/zero_go_guard.rs` | 全仓达成零 `.go` 守卫 |
| **Wave 2** | **Plan 6（M6.5 阶段终验）** | Plan 1–5 全部 | 串行收口 | `tests/baselines/<rust-version>/` 实测数据、最终验收报告、总纲/迁移表/延后清单终稿更新 | 区分离线 CI / 在线实测 / 三平台手测三张证据表 |

> **与 M5 跨阶段提前并行提示**：若后期采用跨阶段并行开发，M6 中的 **Plan 4（六目标发布工作流 `dry_run` + `tests/release_metadata.rs` + 候选包升级框架）** 以及 **Plan 2 的 Eval Runner 引擎骨架**、**Plan 5 的 M0–M4 指南初稿** 仅依赖既有 CLI/升级能力，在 M5 推进期间即可提前原型化；全栈存储终验（Plan 3）、`serve-web-stream` 承重轴用例（Plan 2）与最终签收（Plan 6）须等待 M5 合并后执行。
