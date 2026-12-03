# M1 — Provider 层（arbitrate-deepseek + arbitrate-llm）（详细拆分）

> 状态：**M1（M1.0–M1.4）已于 2026-12-02 签收（PR #9，合并提交 `a9cb9060bb3a873d669cb788add748f963fbeb79`，冻结实现 `d9b5066560a5da520653d103affd765f7315ca6a`，三平台原生 CI [Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298) 全绿）。** 8 项手工在线门控（DeepSeek 5 端点与 OpenCode 目录/聊天/计费资格）显式登记为「未运行（未验证）」，详见 [M1 Provider 契约与验收](../m1-provider-contract.md#m14-阶段验收与签收) 与 [M1.4 交付归档](../archive/m1-stage-acceptance/README.md)。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约见其 Global Constraints，本文隐含包含）。前置：M0 验收通过。
> 源码参照：上游 commit `cb27b90d2979f5f840526100b28ade586d034df9`（与 UPSTREAM-REFERENCE.txt 一致），只读。
> 评审修订 r1（2026-11-23）：钉死流式两层独立重试预算（最坏 4 次 HTTP）与 attempts 计数层；Han 表改完整 Script=Han 属性（钉 Unicode 版本与数据源）；max_tokens 统一契约（anthropic 发送前校验正数）；UA 在线验证移出开工前置、单列 OpenCode 资格验证；一等 lane 保护集补 deepseek-flash；override 整体替换/清空语义。
> 评审修订 r2（2026-11-23）：错误截断钉死 ≤128 字节 + char 边界回退、`…` 计入限制外；gemini 合成 ID 计数作用域钉死单次响应流（修正原「全局递增」误述）。

> 评审修订 r3：以 M0 已归档的本地验收版为基线，明确 M1.0 的类型、测试设施与依赖门禁交付，并校正 OpenAI 终态和空目录安装的验收口径。

## 1. 阶段概述

**目标**：移植双 provider 层，使 M2 的 agent 循环拥有完整的模型访问能力：

- `arbitrate-deepseek`：一等公民客户端，11 个源文件 2,076 行（client/stream/retry/types/resolve/files/fim/search/vision/asr/tts），Go 侧零内部依赖；Rust 侧仅依赖 core + workspace 允许的外部库（reqwest/rustls、serde、tokio）。
- `arbitrate-llm`：通用二层 provider，1,129 行（llm.go 接口/事件 123 + openai 316 + anthropic 375 + gemini 279 + compatible 36）。
- `opencatalog`（500 行）：OpenCode Go 模型目录的网络获取、解析归并、磁盘缓存与刷新编排归 arbitrate-llm；纯价格/上下文基线数据与运行时 override 注册表归 core（core 不引入网络客户端）。

合计 ~3.7k 行源码；上游测试参考 ~5.0k 行（deepseek 3,647 含 smoke 552、llm 945、opencatalog 416），全部按场景用 Rust 重写，不移植 Go 测试代码。

**核心约束**（总纲约束 2/5/11 在本阶段的落点）：

1. arbitrate-deepseek 禁直接/间接依赖 arbitrate-llm；llm 也不依赖 deepseek（允许表：两者各自仅依赖 core）。复用 M0 的 Rust 依赖图检查。M1.0 接入 cargo-deny，并在引入真实 crate 边后复验允许表。
2. 共享消息/usage 领域类型用 `arbitrate-core::types`；API wire codec 在各 provider crate 独立实现，不复用磁盘 DTO（session 持久化形状归 M2 state）。
3. DeepSeek 发送准备在历史**副本**上操作：始终清除 `predicted_next`；带 `tool_calls` 的 assistant 消息**保留** `reasoning_content`，其余消息清除（`stream.go:308-323` 条件规则，勿沿用旧注释的无条件 strip）。其他 provider 依各自 wire 契约翻译。
4. 重试/SSE 解析按本文 §2 行为规格实现；cache 元数据字段名（`prompt_cache_hit_tokens` 等）是服务端协议标识，原样保留；`x-opencode-session` header 原样保留。
5. 全部用例直接用 Rust 编写，构造器注入 M0 mock 地址/传输；不启动或连接 Go harness，不读取历史 Go 数据，不与 Go 输出作字节对照。

**阶段边界**：

- M1 只做 provider 库与目录编排；lane 选择/`buildProvider`/endpoint 优先级解析（glm/opencode/compatible 的 config/env/flag 优先级）属 M2 bin 接线，M1 仅提供构造器与默认 endpoint 常量。
- FIM 由 M2 edit 工具快路径消费；Search 由 M2 websearch 工具消费；ASR/TTS 由 M5 语音前端消费；vision/files 的发送时 resolve 由 M2 agent 发送路径消费；提交时路由（fileroute）与资产库本身归 M2。
- state 不依赖 provider；记忆提炼的模型调用由 M2 agent 编排。
- opencatalog 的启动编排（warm cache 安装 + 后台 keyed 刷新）与 `/model refresh` 入口属 M2/M3 接线；M1 交付库 API + 测试。

**阶段末交付物**：

1. 双 provider crate 全量实现，Rust mock HTTP/SSE 契约测试全绿
2. opencatalog 在 llm 完成获取、缓存与安装，通过 M0 已有的 core override 注册表发布费率和窗口。
3. 在线冒烟与资格验证（均手动运行、永不进 CI）：
   - deepseek 真实端点冒烟：`SEEK_SMOKE=1` + `DEEPSEEK_API_KEY` 双门控
   - OpenCode UA 计费识别资格验证：`SEEK_SMOKE=1` + `OPENCODE_API_KEY` 门控，独立于 deepseek 冒烟；证据=真实网关请求/计费响应记录；**非开工前置**，未验证状态显式登记，不阻塞实现；未验证不得声称计费行为已确认
4. 分层禁令在真实依赖图上生效；固定输入下请求序列化确定性断言

**准入状态**：M0.4 于 2026-11-25 签收。GitHub Actions 对 `main` 的 `527ec07` 完成 Linux、macOS、Windows 原生 CI。M1.0 在功能分支的 `c735b50` 通过三平台 CI，验收已归档。在线 provider 资格验证按上述独立门控执行。[M0 验收记录](../archive/m0-plan4/README.md)

**可复用的 M0 交付**包括 `core::types::Usage`、pricing/budget 基线与 override API、路径解析、基本 HTTP/SSE mock、临时目录和固定时钟。共享消息类型、协议级 mock 扩展及异步取消/退避设施列入 M1.0。[M0 延后登记](../deferred.md)

## 2. 工作分解（WBS）

```
M1
├── M1.0 共享领域类型、传输测试设施与依赖门禁（其余实现批次的前置）
├── M1.1 arbitrate-deepseek（4 批，批内按依赖序）
│   ├── 批A 基础：types(wire 类型) → client → retry
│   ├── 批B 聊天流：stream（SSE/重试泵/终态哨兵/StripReasoningContent）
│   ├── 批C 多模态与文件：vision(双形 codec) → files(Files API) → resolve(FileResolver)
│   └── 批D 工具 API 族：fim · search · asr · tts（相互独立，依赖批A）
├── M1.2 arbitrate-llm（批E：接口/事件 → openai → compatible → anthropic · gemini）
├── M1.3 opencatalog（批F：core 基线/override 确认 → fetch/parse/merge → 缓存 → Catalogue/Install）
└── M1.4 阶段验收（依赖 M1.1–M1.3 全部）
```

M1.0 交付并通过自测后，M1.1 批 A 与 M1.2 接口层可并行；M1.3 依赖 core 契约与 llm 的 HTTP 设施。批序理由：types/client/retry 是 deepseek 全端点公约数；stream 是 agent 主路径最先消费面；vision 的 wire codec 是 files 双形序列化的共站；resolve 依赖 files 的 UploadFile。

### M1.0 共享领域类型、传输测试设施与依赖门禁

| 工作项 | 内容 | 完成判据 |
|---|---|---|
| 上游只读 diff | 对照 UPSTREAM-REFERENCE.txt 锁定 commit，只读 diff pkg/deepseek、pkg/llm、internal/opencatalog 及消费点（cmd/seek/main.go lane 构建、pkg/agent 翻译层）；漂移则更新本文行为规格 | diff 记录归档；本文规格与锁定源码一致 |
| 共享领域类型 | M1.0 在 `arbitrate-core::types` 新增 `Message`、`ChatResponse`，复用 M0 的 `Usage`。覆盖 role/content/name、工具调用及其关联 ID、图片引用（asset 或 URL）、文件引用（asset 或 file_id、expires_at、purpose）、reasoning_content 和 predicted_next。`ChatResponse` 的映射须覆盖响应标识、模型、choices 中的消息及结束原因，以及复用的 `Usage`。M1.1/1.2 各自拥有 wire DTO 与 codec，M2 agent 负责将领域消息投影成通用 llm 请求视图，M2 state 负责磁盘 DTO。 | core 构造包含工具调用、reasoning 和附件的 Rust 样例并验证其领域字段；映射表逐字段标明发送、清除、转换或留在本地。M1.1 的基础和附件 codec、M1.2 的各 adapter 分别用该样例验证适用字段的映射，不引入两个 provider 之间的依赖。 |
| 复用定价和窗口 | M0 已实现 `pricing::set_model_rates/lookup_rate`、`budget::set_limits/known`、`OPENCODE_GO_MODELS` 及工具计价函数。两张表各自整体替换、空表清除。费率表过滤负价并强制平价，窗口表过滤非正值。批 F 负责过滤保护模型并调用这些 API。 | 复跑 M0 的 pricing、budget 和成本锁定用例。跨快照 A→B、空目录与空覆盖表的集成验证归批 F。 |
| User-Agent 身份决策（仅离线规则） | 产品身份按约束 10 适配为 `arbitrate/<version>`（构建期注入 CARGO_PKG_VERSION，dev 构建 `arbitrate/dev`）；UA 构造为纯函数，mock 断言头值；`x-opencode-session` 协议标识原样保留。**网关计费识别不在开工前置**：单列在线资格验证（§1 交付物 3，OPENCODE_API_KEY 门控）；未验证前不得声称计费行为已确认，但不阻塞任何 provider 实现；若验证发现网关硬校验 `seek/` 前缀，按协议标识例外保留并登记决策 | 离线 UA 规则落定 + mock 测试通过；在线验证状态显式登记（未验证/已验证+证据） |
| HTTP 依赖与分层检查 | 在 workspace 选择兼容 Rust 1.90 的 reqwest（rustls）、tokio 和所需 features，按 crate 声明并更新 Cargo.lock。保留 M0 基于 cargo metadata 的直接及传递依赖图测试，在 CI 增加版本固定的 cargo-deny、配置和检查命令。 | 固定工具链下 `--locked` 构建通过；CI 可执行 `cargo deny --workspace --locked check`，依赖图正反例及真实图通过。deepseek、llm 各自仅能依赖本地 core。 |
| Rust HTTP/SSE 测试设施 | 扩展 M0 的 [HTTP mock](../../tests/support/mock_http.rs)，在两个 provider 的集成测试中共享测试辅助模块。记录请求头和原始 body 字节，支持二进制响应及“发送 2xx 头与部分 body 后断连”的脚本。 | mock 自测用虚构凭据检查头值与缺席、无损比对非 UTF-8 字节，从原始 multipart 中读出 purpose 在 file 之前，验证部分响应后客户端收到读错误。现有 JSON/SSE 自测继续通过。 |
| 传输、退避与取消 | 注入 base URL、HTTP client、超时和可控的异步等待机制。默认请求超时 5min，重试退避 500ms，目录抓取独立使用 5s。M0 固定时钟可用于过期判断；重试用可推进的异步时间或注入的 sleeper。 | 测试推进退避时钟后才发下一次请求；退避期间取消后不再发包，等待中的流读取可取消并关闭。用请求计数和事件断言验证，无需实际等待 500ms。 |
| Han 字符判定方案 | TTS 计费字符需**完整 Script=Han 属性**（Go unicode.Han），非 CJK 区块近似——U+3005 々、部首补充 U+2E80–U+2EF3、康熙部首 U+2F00–U+2FD5、杭州数字 U+3021–U+3029、U+3038–U+303A、Ext G/H/I 等均属 Han，区块近似必漏。钉死 Unicode 版本（17.0.0）与数据源（该版 Scripts.txt，URL+摘要入 fixture manifest），生成完整 Script=Han 区间表为静态资产，不引入 unicode-script 依赖；与 Go 内置 Unicode 版本分歧登记（服务端为计费权威，分歧由真实账单冒烟暴露，不运行 Go） | 表驱动：属性内边界（U+3005/U+2F00/U+20000 计 2）、属性外邻近（U+3006/U+3001 计 1）、混合文本 10,000 计费字符上限前/恰/后 |

### M1.1 arbitrate-deepseek 逐文件分析（11 文件）

每模块统一工作模板：**从行为规格提取场景 → 编写 Rust 测试 → 确认 FAIL → Rust 实现 → PASS → 自有格式/边界核对 → commit**。上游测试只读参考，不运行。

| 参考文件 | 源码行 | 测试行 | 职责 | 内部依赖 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|---|
| types.go | 254 | 84 | 领域/wire 类型、模型常量、Usage | 无 | `ModelV41Flash="deepseek-flash"`；ShouldEnableThinking 仅该 id 为 true（退役/未知 id 一律 false，显式 allow-list 非子串匹配）；ChatRequest 字段全集：model/messages/stream/temperature/top_p/max_tokens/tools/tool_choice/response_format/stream_options/thinking{type:enabled\|disabled}/reasoning_effort(仅 high/max 文档化)/safety_check{level:"high"}（nil=字段缺席，未知配置值读作 off）；Usage cache 字段名原样；HitRatio=hit/(hit+miss)，0 总=0；APIError{status,type,code,message}。Rust 领域类型在 core::types，本 crate 定义 wire 形状与映射 |
| client.go | 131 | （经 stream/fim 等覆盖） | 构造器、do、错误解析 | types | DefaultBaseURL `https://api.deepseek.com`；endpoint 常量：chat `/chat/completions`、FIM `/beta/completions`、files `/files`、search/asr/tts `/v1/tools/*`；缺 key 报错（提示 DEEPSEEK_API_KEY）；头：Content-Type/Accept=application/json、Authorization=Bearer；Chat 在请求副本上强制 stream=false；parseAPIError：`{"error":{type,code,message}}` 信封优先（补 status），否则 `status %d: %s` 兜底；5min 默认超时 |
| retry.go | 62 | （经各端点覆盖） | 统一重试策略 | client | maxRetries=1、固定 500ms 退避；可重试=APIError 5xx/429 或任何传输/解码错误；其他 4xx 致命；ctx 取消立即返回且**不**加注释；耗尽加 `(after N attempts)`（N=2）；JSON 重发体字节一致（前缀缓存保温），multipart 重建时按 part 比对；退避期间 ctx 取消返回 ctx 错误。**两层独立预算**：本助手是单次开流/单次调用层（≤2 次 HTTP）；ChatStream 泵层另有 ≤2 次开流（见 stream 行），组合最坏 4 次 HTTP；`(after N attempts)` 的 N 是**本层**尝试数（≤2），非整个 ChatStream 总次数；非流式 Chat/FIM/Search/ASR/TTS/UploadFile 仅本层（≤2） |
| stream.go | 333 | 617 | ChatStream SSE、重试泵、终态事件、发送准备 | client/retry/types | 请求副本强制 stream=true，StreamOptions 缺省补 include_usage=true；事件四类 delta/reasoning_delta/tool_call_delta/done；SSE：空行跳过、仅 `data:` 前缀、payload TrimSpace、`[DONE]` 终止、行缓冲上限 1MiB（超限=读错误）；usage 任一 chunk 携带即 last-wins；finish_reason last-wins；每 choice 事件序 reasoning→content→tool_calls；**emittedAny 门控重试**：任何事件已发出后中断不再重试，按哨兵终态；pump 重试条件=!emittedAny && (streamErr \|\| isEmpty) && ctx 存活，isEmpty=干净关闭且零事件零 finish；终态哨兵 `decode_error:<msg>` / `stream_error:<msg>`（截 128，见 §4 偏差登记）；重试开流失败→stream_error 终态；StripReasoningContent 条件规则（约束 2）+ 始终清 predicted_next，输入永不突变；FormatHitRatio `%.1f%%`/`n/a`；**泵层预算独立于开流层**：最多 2 次开流，每次开流经 retryCall 自身 ≤2 次 HTTP，组合最坏 4 次（503→200 空流→503→200 正常流）；泵层重开前另有 500ms 退避 |
| vision.go | 297 | 287 | ImagePart、双形序列化站、ResolveImages | types | ImagePart{asset,url} 恰一填充；IsVisionModel 显式 allow-list==deepseek-flash；ImageLoader 注入（crate 无文件系统）；ResolveImages never-error：URL 非空或 Asset 空→直通；load 缺失/失败→丢弃 part + Content 追加 `\n\n[image: %s — 本地资产缺失: %s]`；WithoutImages 副本清 images、保留正文标记；**wire 形**：纯文本消息 content 为纯字符串（字节纪律，前缀缓存键），带附件消息 content 数组 [text, image_url…, file…]，序固定 text→images→files；images/files/predicted_next 永不上 wire；Asset-only part 到达 toWire=响亮报错（调用方漏 resolve）；解码容忍 string 与 parts 数组两形（text 按序拼接、image_url→URL part、file→FileID part） |
| files.go | 202 | 499+366(smoke) | Files API 上传即解析 | client/retry | FileMaxBytes=100MiB；purpose 闭集 user_data/text_recognition/rich_layout_recognition，集外=发送前拒绝；UploadFile 前置校验：nil/空 filename/空 data/超限/非法 purpose；**multipart 字段序 purpose 先于 file（API 拒绝反序，钉原始 part 流测试）**；每次尝试重建 body（重试内容一致，仅 boundary 不同）；FileObject{id,object,bytes,created_at,filename,purpose,page_count,expires_at}；仅 2xx 计 billable（page_count 为计费依据）；FilePart 双形：asset 持久形/file_id 发送形，expires_at unix 秒 0=永久，purpose ""=text_recognition（legacy） |
| resolve.go | 256 | 518 | FileResolver 发送时物化 file_id | files/types | Load/Upload/Now 三注入（nil 降级）；进程级传输缓存 key=asset+\x00+purpose（purpose 空归一化），**非状态**：无磁盘、丢失代价≤一次重解析；expiredUnix：expiresAt>0 && now≥expiresAt；live id 直通→缓存命中→本地资产重上传；上传失败 never-error：丢 part + `\n\n[file: %s — 附件不可用: %s]`（asset 空显示 `?`）；无 resolver 时 live id 仍可发送；全部 parts 失败→Files=nil；WithoutFiles 副本清 files 保留标记；输入切片/消息永不突变；缓存并发安全（短临界区，锁内无 await） |
| fim.go | 77 | 174 | FIM 补全 | client/retry | `/beta/completions`（legacy completions 形，非 chat）；Prompt 必填非空；Model 空缺省 deepseek-flash；suffix/max_tokens/temperature/stop；**仅非流式**（流式 FIM 上游有意推迟，Rust 同样不做）；重试同策略 |
| search.go | 106 | 219 | 独立 Search API | client/retry | `/v1/tools/search`；query 1..128 **Unicode 字符**（rune 计数非字节）；count 0=服务端默认(10)，1..50，负数拒绝；OriQuestion/Localization/NeedContent 有意不建模；SearchResult{rerank_score,title,url,snippet,summary,content(恒 ""),site_name/site_icon(可空),date(RFC3339 可空),authority(0..4,-1)}；results 空=空数组非 null；按成功请求计费（core pricing.SearchCost），仅 2xx 计 billable |
| asr.go | 203 | 352+101(smoke) | 独立 ASR | client/retry | `/v1/tools/asr`；multipart 单字段 `file`；≤8MiB；magic 判定 RIFF/WAVE vs OggS，未知 magic 拒绝；WAV 时长预检=**chunk 遍历**（fmt byteRate 在 payload+8、data size 钳制到缓冲区、字对齐 pad、跳过 LIST/INFO；ok=false 视为无法预检而非拒绝，服务端权威）；>120s 拒绝；Ogg 不做时长预检；filename audio.wav/audio.ogg；DurationMS 为计费依据（pricing.ASRCost 向上取整秒）；非流式 by design |
| tts.go | 155 | 345+85(smoke) | 独立 TTS | client/retry | `/v1/tools/tts`；JSON 请求→**原始音频字节**响应（无信封/request_id）；TTSBillableChars：每 rune 计 1，Han 计 2（M1.0 区间表）；≤10,000 计费字符；64KiB body 上限被字符上限影子覆盖（只留常量作文档绊线，不强制）；voice ""/stella/tide、format ""/wav/pcm（opus 仅 WebSocket，拒绝）；空音频 body 报错；mid-body 传输死亡按传输错误重试；仅 2xx 计 billable，调用方以 TTSBillableChars(req.Text) 计价 |

**批C 补充**：vision 与 files 共享 wire content 数组序列化站（上游同文件），Rust 将共站 codec 放一处（vision 模块或独立 wire 模块），files/resolve 复用；双形解码容忍是 wire 边界能力，session 磁盘形状由 M2 state 独立定义，不因此耦合。

### M1.2 arbitrate-llm 逐包分析（5 单元）

| 参考单元 | 源码行 | 测试行 | 职责 | Rust 重写要点 / 行为边界 |
|---|---|---|---|---|
| llm.go | 123 | 无独立测试 | Provider 接口 + 规范消息/事件 | trait Provider：chat_stream(req)→事件流 + name()；ChatRequest{model,messages,tools,max_tokens,session_id}；**max_tokens 统一契约**：0=provider 默认仅对 openai/gemini 成立（字段省略走服务端默认）；anthropic 无服务端默认，调用方必须传正数，adapter 发送前校验 0/负→明确错误（不序列化无效请求）；M2 agent 构造时归一化 0→16384（镜像上游 agent.go:330），合规调用方永不触达校验；Message{role,content,tool_calls,tool_call_id,tool_name}；事件四种：TextDelta、ToolCallDone（**完整组装后**发一次）、TurnDone{finish_reason,input/output/cached_input_tokens}、ErrorEvent（发后立即关流）。CachedInputTokens=0 语义为「无缓存信息」，agent 按 miss 全价计（保守不低估）。此处 Message 为 llm 接口的请求视图，wire 转换归各 adapter。M2 agent 负责从 core 领域消息构造该视图。Go channel→tokio mpsc（缓冲 16）或等价 Stream，ctx 取消→关流停读 |
| provider/openai | 316 | 328 | OpenAI Chat Completions + 兼容端点 | 默认 URL 为**完整 POST 目标** `https://api.openai.com/v1/chat/completions`；stream=true + include_usage；消息翻译：tool→content+tool_call_id+name；assistant 带 tool_calls→tool_calls 数组且 **content 字段恒在、值为 null**（Go any 无 omitempty，钉死）；assistant 无 tool_calls→纯 content；tool 累积按 index：id/name 最后非空胜、arguments 追加；ToolCallDone 按 index 0..n-1 连续发射，**遇空洞即停**；finish_reason 取各 chunk 中最后一个非空值原样发入 TurnDone，全程缺失或空则为 ""（锁定源码 pkg/llm/provider/openai/client.go:302–315）；usage.prompt_tokens_details.cached_tokens→CachedInputTokens（GLM lane 缓存报告），缺省 0；**无重试**：非 2xx 在开流前返回 Err；SSE 解码失败/ctx 取消→ErrorEvent+关流；UA 自标识（M1.0 决策）；SessionID 非空→`x-opencode-session` header，空→不发（字节一致）；OpenCode lane 缺 session header=硬 400 MissingSessionID（上游 2026-11-18 实测），M2 该 lane 必须恒传 |
| compatible | 36 | 无独立测试 | OpenAI 兼容包装 | 委托 openai 客户端 + 自定义 base URL + Name 标签（GLM/OpenCode/Ollama 等 lane 共用）；仅覆盖 name()，chat_stream 直委托 |
| provider/anthropic | 375 | 398 | Anthropic Messages API | `/v1/messages`；头 x-api-key + anthropic-version `2023-06-01` + accept text/event-stream；首条 system 消息提取到顶层 system 字段；**连续 tool 结果归并为单条 user 消息**（tool_result blocks）；assistant 带 tool_calls→content blocks（非空 text 在前，tool_use 随后；空 arguments→`{}`）；max_tokens 字段恒在（**发送前校验正数**，0/负明确报错——上游透传 0 靠调用方构造时归一化兜底，Rust 显式校验为强化偏差；M2 归一化 0→16384 镜像上游）；SSE 事件机：message_start(usage)→content_block_start(tool_use 按 index 登记)→content_block_delta(text_delta 发 TextDelta/input_json_delta 累积)→content_block_stop(发 ToolCallDone 并删除)→message_delta(stop_reason+output usage)→message_stop(发 TurnDone 终止)；**无 [DONE]**；scanner 干净 EOF 但无 message_stop→静默关流（不发 TurnDone，钉死该行为）；读错误且 ctx 存活→ErrorEvent；finish_reason 透传原始 stop_reason（end_turn/tool_use/max_tokens，**不**归一化——接口注释与实现分歧，以函数行为为准，M2 按 provider 分别处理）；无重试 |
| provider/gemini | 279 | 219 | Gemini streamGenerateContent | URL `{base}/v1beta/models/{model}:streamGenerateContent?key={key}&alt=sse`（**key 在 query**，wire 契约保留；错误消息必须脱敏 key，见 §4）；全部 system 消息收集为 systemInstruction.parts（无 role 字段）；tool→user content functionResponse{name,response:{content}}；assistant→model role parts（text + functionCall；arguments 解析为 map，非法 JSON 静默→空 map）；空 assistant parts→[{text:""}]；tools→单 functionDeclarations 列表；maxTokens>0→generationConfig.maxOutputTokens；响应：functionCall→ToolCallDone **合成 ID `gemini_<n>`**（n **单次响应流内**从 0 递增，每次 chat_stream 调用独立计数——上游 parseStream 局部变量；非实例/进程级，并发请求互不影响），args 重序列化；text→TextDelta；usageMetadata last-wins；finish 归一化：有 functionCall→tool_calls；STOP/""→stop；MAX_TOKENS→length；其他→stop；无重试 |

### M1.3 opencatalog（llm 模块 + core 数据）

三设计规则（照搬）：**静态为底、动态为顶**（启动时以 Embedded 为基线，刷新抓取或解析失败时保留最近一次成功安装的快照，启动和推理可继续）；**仅 keyed 获取**（空 key=硬错误，不匿名抓公开列表）；**永不进 prompt**（目录只喂菜单/成本显示/compact 阈值，刷新不动前缀缓存）。

| 工作项 | 行为规格 | 完成判据 |
|---|---|---|
| Fetch | GET `https://opencode.ai/inference/go/v1/models`；Bearer key + Accept json + 自标识 UA；默认客户端 5s 超时；body 上限 1MiB；非 2xx 错误携带 ≤512 字节 body 片段；空 key 硬错误 | mock 覆盖：无 key/403/超时/非 JSON/超限 body |
| Parse | 丢弃 id 空、type≠chat、无 api["chat-completions"] 的行；factor=multipliers 最大因子（≥1.0），三价 ×factor（显示峰值价，估高不估低）；free=input 与 output 价均 0；零可用行=错误（防清菜单） | 表驱动：过滤/因子/free/空结果 |
| merge | 内置序优先（仅保留端点仍在列的 id），新 id 按端点返回序追加，端点已删 id 丢弃 | 序稳定性 + 增删用例 |
| label | `free · 1M ctx · vision · Name` 以 ` · ` 连接，55 rune 截断加 `…`；contextLabel ≥1M→`1M ctx`、≥1000→`%dK ctx`、否则空；vision=任一 input modality 前缀 image/ 或 video/ | 边界 rune 数/窗口值测试 |
| Snapshot/Install | Fresh<24h；Usable<7d 且非空；Install 跳过空 id 与**一等 lane 保护集 {deepseek-flash, deepseek-v4-pro, glm-5.3}**（由 M1.3 安装层过滤；上游 directLaneIDs 漏 deepseek-flash，Rust 补全为强化偏差：目录动态新增同名 id 时直连价格/峰谷属性/窗口不被 override；Go lane 用 deepseek-v4.1-flash，无合法冲突）；卡强制 flat-rate（不套峰谷）；context>0 才装 limit；经 core override 注册表**整体替换**安装（空表清空，下架模型无残留） | 安装后 lookup_rate/known override 优先；保护集全成员（含 deepseek-flash）价格/峰谷/窗口不变；快照 A→B（删模型）后旧 override 同步移除；已锁定 turn 不重算 |
| 磁盘缓存 | `<arbitrate home>/opencode-catalog.json`（core::paths；文件名保留）；原子写 tmp+rename；LoadCached 缺失/损坏/空列表→ok=false（绝不阻塞启动）；SaveCached best-effort（只读 HOME 不失败已完成的内存刷新） | SEEK_HOME 临时根；损坏/只读/崩溃中途用例 |
| Catalogue | RwLock 并发安全；New 以 Embedded() 播种（core OpenCodeGoModels + budget 窗口 + pricing 卡，free 由 -free 后缀检测）；Catalogue::Install 收到零模型快照时保留当前目录及两张覆盖表；有效非空快照经过保护集或窗口值过滤后，某张覆盖表为空时仍将空表传给对应 setter，清除该表旧覆盖；Refresh=fetch→install→best-effort save，失败不动当前目录；Enabled：SEEK_OPENCODE_CATALOG=off/0/false/no 禁用（SEEK_* 保留） | 并发读写测试；禁用开关；Refresh 失败保旧 |

### M1.4 阶段验收

M1.4 于 2026-12-02 签收（PR #9，合并提交 `a9cb9060bb3a873d669cb788add748f963fbeb79`，冻结实现提交 `d9b5066560a5da520653d103affd765f7315ca6a`）。本机 macOS（`aarch64-apple-darwin` / Rust `1.90.0`）`cargo test --workspace --locked` 通过 73 套件 488 passed / 0 failed / 5 ignored（2 个既有生成器 + 3 个手动双门控在线冒烟），`--release` 产品 UA `arbitrate/0.1.0` 复验 13/13 通过；三平台原生 CI（[Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298)）Linux（含 `cargo-deny` 与 `musl`）、macOS、Windows（含原生构建）一次全绿。全部 8 项手工在线门控（DeepSeek 5 端点与 OpenCode 目录/聊天/计费资格）显式登记为「未运行（未验证）」。[M1.4 交付归档](../archive/m1-stage-acceptance/README.md) · [M1 Provider 契约与验收](../m1-provider-contract.md#m14-阶段验收与签收) · [延后登记](../deferred.md#延后登记m14-末)

- [x] M1.0 的共享领域样例在 core 通过测试，两端分别验证工具调用、reasoning 和附件到各自 wire 的映射。Usage 复用 M0 的字段和计数语义。
- [x] 两端的 Rust 集成测试可复用协议 mock。自测覆盖头、二进制收发、multipart 顺序和 2xx 后部分响应断流；异步退避可推进、可取消，取消后请求次数不增加。

- [x] deepseek 全端点 Rust mock 测试全绿：Chat/ChatStream/FIM/UploadFile/Search/ASR/TTS；SSE 边界（[DONE]/空行/粘包/非 data 行/1MiB 超限）、错误/超时/重试用例覆盖
- [x] 重试语义钉死：5xx/429/传输重试一次、其他 4xx 致命、ctx 取消不注释、emittedAny 后不重试、isEmpty 重试、JSON 重发体字节一致；multipart 重试比较 part 次序、元数据和原始载荷，允许 boundary 不同；**两层独立预算**组合场景 503→200 空流→503→200 正常流断言恰 4 次 HTTP；`(after 2 attempts)` 为单次开流层计数非总次数；非流式端点 ≤2 次
- [x] 三类消息 reasoning 保留/清除表驱动测试（带 tool_calls assistant 保留、无 tool_calls assistant 清除、非 assistant 清除）；predicted_next 全部移除；原始历史不变（副本语义）
- [x] mock server 完整续轮：thinking→tool call（含 reasoning_content 回传）→tool result→再次请求；按 API 规格断言请求字段；多次工具续轮、图片/文档 content 数组编码、cache 元数据字段名
- [x] vision/files：双形 codec（纯文本字符串形字节纪律、附件数组形 text→image→file 序）、Asset-only 响亮报错、ResolveImages/ResolveFiles never-error 降级注记文案、FileResolver 过期/缓存/purpose 隔离/并发、Without* 副本语义
- [x] Files multipart **purpose 先于 file** 原始 part 流断言；前置校验五项；仅 2xx billable
- [x] ASR WAV chunk 遍历（LIST/INFO 跳越、pad、钳制、ok=false 不拒绝）、magic 拒绝、Ogg 免预检；TTS **完整 Script=Han 区间表**（U+3005 计 2/U+3006 计 1/部首/Ext B 边界、混合文本 10,000 上限前/恰/后）、voice/format 闭集、空 body、原始字节响应
- [x] llm 四 provider：请求翻译字段映射逐条断言（openai content:null、finish_reason 用多 chunk 的 `length` 后接空值验证最终仍为 `length`，全程无值则为空串；anthropic system 提取/tool 归并/空 args `{}`、gemini systemInstruction/functionResponse/合成 ID/finish 归一化）；SSE 事件机、ErrorEvent 后关流、无 message_stop 静默 EOF、无重试语义；anthropic max_tokens 0/负发送前明确报错、正数透传；gemini 合成 ID 单次流内从 0 计数、并发请求独立可重复
- [x] OpenCode lane：UA 自标识（离线纯函数+mock 头断言）+ x-opencode-session 注入/缺席字节一致；SessionID 空不发 header；在线计费识别资格验证状态登记（未验证不声称确认）
- [x] opencatalog：Fetch/Parse/merge/label/Install/缓存/Enabled 全用例；**保护集 {deepseek-flash, deepseek-v4-pro, glm-5.3}** 同名目录行不改直连价格/峰谷/窗口；**override 整体替换**：快照 A→B（删模型）后 lookup_rate/known 回落。零模型快照保持现有目录与覆盖；非空快照仅含保护模型时两张旧覆盖表均清空。若仅窗口表过滤为空，只清旧窗口覆盖，保留本次安装的费率。刷新失败保留原快照
- [x] 固定输入下请求序列化可重复、同配置跨启动稳定（serde 字段序固定）；审查自有期望样例与请求不变量，不与 Go 输出字节对照
- [x] Rust 1.90 使用提交的 Cargo.lock 和所选 features 构建通过。CI 中 M1.0 新增的 `cargo deny --workspace --locked check` 与既有 Rust 依赖图测试均通过：deepseek 无直接/间接 llm 依赖（真实 crate 边）；llm 不依赖 deepseek；两者仅 core
- [x] 三平台 CI 绿（fmt/clippy/test --workspace --locked + musl）；smoke 永不进 CI
- [x] 偏差登记清单（§4）评审通过；契约变更回写 M0 §3 与总纲

## 3. 接口契约（供 M2 agent/tools/bin 消费，prose 定义）

| 模块 | 能力 | Rust 语义与验证要求 |
|---|---|---|
| arbitrate-core::types | M1.0 交付 Message、ChatResponse，复用 Usage | 共享领域字段及样例由 core 持有；各 provider 分别实现 wire 映射，通用 llm 请求视图由 M2 agent 构造。 |
| arbitrate-deepseek::Client | 构造器接收 api_key、base_url、reqwest ClientBuilder 和超时。退避通过 with_sleeper 注入；chat（非流式）、chat_stream（事件流）、fim、upload_file、search、asr、tts | 全部端点共享 retry 策略；请求副本语义（调用方请求永不突变）；事件流取消即关；错误类型区分 APIError（含 status）与传输/解码错误 |
| arbitrate-deepseek::发送准备 | strip_reasoning_content（条件规则）、resolve_images、resolve_files、without_images/without_files | 均在副本上操作；never-error 降级注记；FileResolver 三注入 + 进程级传输缓存；M2 agent 发送站按 strip→resolve 顺序调用（顺序本身不敏感，但 toWire 前必须完成 resolve） |
| arbitrate-deepseek::wire | ChatRequest 序列化（双形 content）、响应/流 chunk 解码、Usage cache 元数据 | 纯文本消息字符串形字节纪律；协议字段名原样；序列化确定性可断言 |
| arbitrate-deepseek::模型判定 | should_enable_thinking / is_vision_model | 显式 allow-list（仅 deepseek-flash）；未知 id 降级路径由 M2 路由注记 |
| arbitrate-llm::transport | `TransportClient::new(default_headers, use_system_proxy)`、`Transport::new(client, base, timeout)` | 客户端默认头过滤 `x-opencode-session`。OpenAI 系按每次请求的 session 参数设置该头，空值时线上请求省略。 |
| arbitrate-llm::Provider | trait：`chat_stream` + `name`；`OpenAiProvider::new`/`with_options`（接收 `TransportClient` 与超时）、`CompatibleProvider::new`、`AnthropicProvider::new(base_url, api_key, use_system_proxy)`、`GeminiProvider::new(base_url, api_key, use_system_proxy)` | 事件四种；TurnDone finish_reason 按 provider 实际行为（openai/compatible 透传最后一个非空值，未出现则为空串；gemini 按批 E 规则归一化；anthropic 透传原始 stop_reason）；CachedInputTokens 0=无信息；无重试；SessionID 仅 openai 系消费；max_tokens：openai/gemini 0=省略字段走服务端默认，anthropic 必须正数（adapter 发送前校验） |
| arbitrate-llm::opencatalog | 单进程全局 `Catalogue` 发布者（`new`/`install`/`rows`/`snapshot`/`refresh`）、`fetch`/`parse`、`load_cached`/`save_cached`/`enabled`、`default_client` | 初始使用内置基线，抓取或解析失败保留当前目录；仅 keyed；Rust 私有 Unix 秒 `fetched_at` JSON 缓存（`serde_json/float_roundtrip` + 独占临时文件原子写）；`Catalogue::install` 忽略零模型快照；有效快照整体替换 override，过滤所得空表清除对应旧覆盖；一等 lane 保护集 {deepseek-flash, deepseek-v4-pro, glm-5.3}；启动/刷新编排留 M2/M3 |
| arbitrate-core::pricing/budget（M0 契约，M1.0/M1.3 确认与扩展） | `set_model_rates`/`lookup_rate`/`embedded_rate`、`set_limits`/`known`/`embedded_limit`、`OPENCODE_GO_MODELS` 基线、`search_cost`/`asr_cost`/`tts_cost` | override **整体替换**（空表清空）、并发安全、flat-rate 强制、负价/≤0 丢弃；已锁定 turn 不重算；M1.3 新增 `embedded_rate` / `embedded_limit` 只读访问静态编译表（不受运行时覆盖影响）；一等 lane 保护由 llm::opencatalog 的安装层负责 |

## 4. Rust 技术映射与行为偏差登记

| Go 机制 | Rust 映射 | 偏差/注意 |
|---|---|---|
| goroutine + chan（缓冲 16） | tokio mpsc / 等价 Stream + 取消令牌 | 关流语义与 ctx 取消逐用例对齐 |
| bufio.Scanner 1MiB 行缓冲 | 带上限行读取 | 超限行为对齐（读错误→streamErr） |
| retryCall 泛型 + sleepCtx | async 重试助手 + tokio sleep（可注入退避） | 注释文案 `(after N attempts)` 原样 |
| truncate 字节截断 s[:128] | **char 边界安全截断** | Go 可劈裂 UTF-8；Rust 截断后**字节数 ≤128**，向前退到最近合法 char 边界（保上游字节预算意图，非 128 个标量值）；`…` 追加在限制**外**（与上游 s[:n]+"…" 一致）；哨兵前缀不变；测试覆盖 ASCII 恰 128/129、中文跨边界回退、多字节字符边界；登记偏差 |
| StripReasoningContent 浅拷贝（共享 slices） | 深克隆副本 | 语义等价（输入不突变）；Rust 所有权天然保证 |
| json.Marshal 结构体字段序 | serde 字段序固定 | 请求对象键序可与 Go 不同（API/缓存不敏感，上游注释明示）；消息级字节纪律保留 |
| debug.ReadBuildInfo UA | 构建期 CARGO_PKG_VERSION 注入 | 产品身份 arbitrate（M1.0 决策 + 网关识别风险） |
| sync.Mutex/RWMutex | std Mutex/RwLock（锁内无 await） | FileResolver 缓存与 Catalogue 并发测试 |
| reqwest 错误 Display 含完整 URL | 错误包装**脱敏 query key** | gemini key 在 URL；Go url.Error 同样含 URL，Rust 主动脱敏为安全强化，登记偏差 |
| unicode.Han | 完整 Script=Han 区间表（Unicode 17.0.0 Scripts.txt 生成，版本+URL+摘要入 manifest） | 非区块近似；U+3005 等属性内字符计 2；与 Go 内置 Unicode 版本分歧登记 |
| directLaneIDs 上游漏 deepseek-flash | 保护集补全一等 lane 全 id | 强化偏差：防目录同名行覆盖直连价格/峰谷/窗口 |
| anthropic max_tokens 上游透传 0（调用方归一化兜底） | adapter 发送前校验正数 | 强化偏差：无效请求本地明确报错，不发无效 wire；M2 归一化 0→16384 镜像上游 |
| multipart.Writer 字段序 | 手工/库构造保证 purpose→file | 原始 part 流测试钉死 |

> 完整全阶段偏差审计与逐条用例映射（D-01–D-14，含 Anthropic 顶层 `data: null` 忽略特例、Gemini 跳过集合内 `null` 元素、OpenCode 目录严格体上限与凭据脱敏、SSE 行上限与截断规则等）见 [M1 Provider 契约与验收 §全阶段行为偏差总表](../m1-provider-contract.md#全阶段行为偏差总表d-01d-14)。

## 5. 风险与对策（阶段内）

| 风险 | 对策 |
|---|---|
| SSE/重试语义细节漂移（emittedAny 门控、isEmpty、哨兵文案） | §2 行为规格逐条转表驱动用例；mock 可脚本化分片/中断/粘包 |
| 各 provider 翻译层字段映射遗漏（content:null、tool 归并、合成 ID） | 请求不变量断言 + mock 记录原始请求体逐字段核对 |
| UA 产品身份与网关识别冲突 | 离线规则先行不阻塞；在线资格验证（OPENCODE_API_KEY）独立登记，未验证不声称确认；必要时按协议标识例外保留 |
| multipart 字段序/边界重建差异 | 原始 part 流测试；重试 body 内容一致性断言 |
| WAV 启发式解析边界（placeholder size、pad、LIST） | 构造畸形/边界 WAV 字节样例表驱动 |
| opencatalog override 错价（同名覆盖、峰谷折扣、追溯重算、残留） | 保护集补全 deepseek-flash + 整体替换/清空测试（A→B）+ flat-rate 强制 + 约束 3 锁定回归 |
| gemini key 泄漏到错误/日志 | 错误脱敏 + 测试断言错误字符串不含 key |
| 上游漂移 | M1.0 只读 diff + UPSTREAM-REFERENCE.txt |

## 6. 工作量估计（粗）

上游参考规模源码 3.7k + 测试 5.0k 行。Rust 测试按场景重写，不以行数对应为目标。deepseek 约占 55%（stream/resolve/vision 边界最密），llm 约 25%，opencatalog 约 15%，契约确认与验收约 5%。 Files/ASR/TTS smoke 与 UA 网关核实需真实 key，预算外单独登记。

## 7. 后续

M1 全部 9 份子计划（M1.0、M1.1 批 A–D、M1.2 批 E 首段与二段、M1.3 批 F、M1.4 阶段验收）均已完成实现、归档与三平台原生 CI 签收，最终汇总见 [M1 Provider 契约与验收](../m1-provider-contract.md#m14-阶段验收与签收) 与 [M1.4 交付归档](../archive/m1-stage-acceptance/README.md)。契约变更已回写本文 §3、[M0 §3](m0-scaffold-core.md#3-接口契约供下游-crate-消费-prose-定义) 与 [总纲](../seek-rust-rewrite-plan.md)。后续按总纲推进 M2（[plans/m2-headless-agent.md](m2-headless-agent.md) 详细拆分）；8 项手工在线门控待注入真实凭据后按 [延后登记](../deferred.md#延后登记m14-末) 补验。
