# M1 Provider 契约与验收

M0.4 签收提交为 `527ec07b98190c4d8a4ab4ef58b5eb58faa7c705`。当前分支包含该提交。M1.0 启动时复跑 `types`、`pricing`、`budget`、`cache`，69 项通过。缓存跨模型和跨费率时段的成本锁定回归通过。[M0 签收记录](archive/m0-plan4/README.md)

## 上游参照

`UPSTREAM-REFERENCE.txt` 锁定 `cb27b90d2979f5f840526100b28ade586d034df9`。只读核对 `pkg/deepseek`、`pkg/llm`、`internal/opencatalog`、`cmd/seek/main.go` 和 `pkg/agent`。参考 checkout 的 HEAD 与指定 SHA 一致，这些路径没有已提交差异、工作区差异或未追踪文件。

| 领域字段 | DeepSeek（批 A/B/C） | 通用视图（M2 投影，批 E 适配） |
| --- | --- | --- |
| role、content、name | 文本形或带附件的 content 数组。保留适用的 name | 保留角色和正文。工具结果的 name 成为 tool name |
| tool_calls 的 id、kind、name、arguments 和 tool_call_id | 保留工具标识和结果关联。wire 流式 index 用于分片重组 | 投影 id、name、原始 arguments 字符串和结果关联 |
| reasoning_content、predicted_next | 准备请求副本时，仅带工具调用的 assistant 保留 reasoning，所有消息清除 prediction | 两字段留在领域历史 |
| 图片 asset/url、文件 asset/file_id/expires_at/purpose | asset 用于解析，URL/file_id 用于发送。批 C 验证文本、图片、文件依次编码 | 原正文按图片数、文件数依次追加提示。数量为零时跳过该类提示，附件留在领域历史 |
| id、object、created、model、choices、Usage | 响应 DTO 映射到领域值，保留 choice 顺序、index、message、finish_reason 和 Usage 五项计数 | OpenAI 保留最后非空结束原因，Anthropic 透传原值，Gemini 按批 E 规则归一化 |

M2 投影用例以正文「资料」、两张图片和一个文件为输入，断言下列 Rust 字符串及原消息未变。无附件保留原正文，单类附件仅追加对应提示。

```rust
"资料\n\n[image: 2 张图片未透传 — 当前 provider 不支持图片输入]\n\n[file: 1 个文档未透传 — 当前 provider 不支持文件输入]"
```

OpenAI 和兼容适配器向配置的完整 URL 发送 POST。M2 的 lane 构造负责选择 endpoint 和 session。目录收到空快照时保留当前状态。有效快照过滤所得空覆盖表清除对应旧表，安装层保护 deepseek-flash、deepseek-v4-pro、glm-5.3 三个一等模型。目录的 HTTP 和安装测试归批 F。

OpenCode 真实网关计费资格为未验证。离线 UA 测试验证请求头，真实计费证据按 M1 的独立门控获取。

## 传输依赖与审计

Rust 1.90.0 的锁文件解析选定 reqwest 0.12.28（rustls 后端）及 Tokio 1.54.1。两个 provider 的本地依赖各为 core，依赖图的正反例通过。九个自有 package 继承根 MIT 声明。

全工作区 cargo-deny 0.20.2 审计包含 arbitrate-deepseek、arbitrate-llm、reqwest 和 rustls。0.18.4 无法解析当前 RustSec 数据库中的 CVSS 4.0 公告，因此固定较新的二进制版本。四类检查均通过。webpki-roots 1.0.12 的 CDLA-Permissive-2.0 例外限于该版本，依据该包的 Cargo.toml 许可字段。

## TTS 字符表

Han 判定使用 Unicode 17.0.0 的 Script 属性完整区间表。Rust 生成器从仓库内 Scripts.txt 提取区间，普通测试逐区间比对并检查 10,000 的边界。Unicode 数据版本与上游运行时内置表可能不同，线上账单另验。[数据来源](https://www.unicode.org/Public/17.0.0/ucd/Scripts.txt) · [fixture 摘要与许可](../tests/fixtures/manifest.json)

## M1.0 签收

验收对象为功能分支 `feat/m1-provider-foundation` 的 `c735b50ef23b9ff0dcf34c7857453f102b2b37ff`。本机使用 Rust 1.90.0，目标为 `aarch64-apple-darwin`。工作区测试 310 项通过、0 项失败、2 项忽略。两个忽略项是显式 fixture 和 Han 区间表生成器，均以单独的生成命令运行通过。常规门禁运行后，Cargo.lock、fixture 和生成表均通过 Git 差异检查。

| 执行环境 | 通过项 |
| --- | --- |
| 本机 macOS | 格式检查、严格 Clippy、锁定构建和全工作区测试。两个 provider 的 all-targets Clippy 与 llm 发布构建的 5 项 HTTP 测试也通过 |
| Linux runner | 格式检查、严格 Clippy、锁定测试、cargo-deny 审计和 musl 目标检查。[Linux job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45556651228/job/139010209726) |
| macOS runner | 格式检查、严格 Clippy 和锁定测试。[macOS job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45556651228/job/139010209489) |
| Windows runner | 原生构建与链接、格式检查、严格 Clippy 和锁定测试。[Windows job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45556651228/job/139010209756) |

额外运行的全工作区 all-targets Clippy 报告了 M0 测试文件 `i18n.rs`、`pathop.rs` 和 `config.rs` 中的既有 lint。M1.0 计划和 CI 规定的全工作区严格 Clippy 已通过。

| 签收项 | 证据与下游验收 |
| --- | --- |
| 领域字段与定价 | `provider_messages` 验证共享样例，`types`、`pricing`、`budget`、`cache` 验证 M0 契约。批 A 核对响应和文本，批 C 核对附件副本，批 E 核对通用字段映射，批 F 核对覆盖表安装。M2 验证正文中的附件数量、提示顺序和原文 |
| 依赖图与锁文件 | `dependency_graph` 的六项测试通过，九个本地包继承 MIT。固定版本的 cargo-deny 覆盖两个 provider、reqwest 和 rustls。Linux 原生审计和 musl 目标检查通过 |
| HTTP/SSE fixture | 两端 `http_fixture` 与原 `mock_http_selftest` 验证重复头、multipart 顺序、二进制数据、200 后断流和 SSE 暂停。批 B/C/E 分别补充实际 decoder、上传和适配器事件测试 |
| 请求与取消 | `Transport::request` 接收目录相对路径，`openai_request` 接收完整 URL。测试验证 session 有无、默认与注入超时、debug/release UA。批 A/B 使用 `wait_retry` 和 `until_cancelled`。退避测试在 499ms 仍等待、500ms 完成，在 0ms 取消后立即返回。400ms 和 600ms 的临时变更均被捕获，还原后连续三次专项通过。批 F 使用 5 秒目录超时 |
| Han 字符与限额 | Han 专项和 fixture SHA-256 检查通过。批 D 使用 `tts_billable_chars` 和 `TTS_MAX_BILLABLE_CHARS` 验证发送前的上限及成本计算 |
| 线上资格 | OpenCode 网关计费仍待真实凭据下的独立验证。M1.4 记录实际证据 |

M1.0 已签收。批 A 和批 E 的接口层可分别推进，批 F 可使用现有 core 注册表和 llm HTTP 入口。[全部 CI 任务](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45556651228)

## 归档复评

复评在 Task 5 发现 reqwest 在发送时会补入默认头。修复提交 `eb2f243a7cf3e244e91712abfc0ffe69b944910e` 让 llm 的 `Transport::new` 接收 `TransportClient`。`TransportClient::new(default_headers, use_system_proxy)` 在创建客户端前过滤 `x-opencode-session`，请求的 session 值由单次调用提供。回归测试经注入客户端的 builder 实际发送，断言空 session 省略该头、非空 session 发出唯一的指定值、其他默认头仍可传输。

修复前回环回归因出现默认 session 而失败。修复后工作区测试 310 项通过、0 项失败、2 项显式生成器忽略，llm 发布构建的 5 项 HTTP 测试全部通过。格式检查、工作区严格 Clippy 和 llm all-targets 严格 Clippy 均通过。修复提交的 Linux、macOS、Windows CI 复验成功。[复评修复 CI](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45564046570)

八项任务的执行步骤和验收标准已随仓库保存。快照同期更新 llm 客户端签名和线上请求头断言。[M1.0 执行计划快照](archive/m1-provider-foundation/2026-11-25-m1-plan1-provider-foundation.md)

## M1.1 批 A 验收

实施以 `dd4bfd4502bfd17d7c7436b5c29cdd92268c097f` 为 M1.0 基线。批 A 验收提交为 `34712269a5f550590a6576c81b5d4945a709664c`，分支为 `feat/m1-deepseek-batch-a`。[执行计划快照](archive/m1-deepseek-batch-a/2026-11-25-m1-plan2-deepseek-batch-a.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0。锁定构建、格式检查、全工作区严格 Clippy 和 DeepSeek all-targets Clippy 通过。工作区测试 330 项通过、0 项失败、2 项显式生成器忽略。cargo-deny 0.20.2 的 advisories、bans、licenses 与 sources 四项检查通过。
- Linux、macOS、Windows 原生 CI 均通过。Linux 的 cargo-deny 和 musl 检查通过，Windows 原生构建通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45603344276/job/139167695159) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45603344276/job/139167695488) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45603344276/job/139167695313)

| 交付 | 证据与接口 |
| --- | --- |
| 纯文本 wire codec | `wire::encode_chat` 和 `wire::decode_chat` 复用 core 领域类型。出站省略工具索引和预测字段，入站保留工具索引和缓存计数。wire 测试校验固定字节、可选字段及 JSON 类型。批 C 在现有 codec 加入附件双形。 |
| Client 构造与单次操作 | `Client::new` 使用默认端点和 300 秒超时。`Client::with_options` 接收 `reqwest::ClientBuilder`，保留调用方设置的合成默认头，并在构造时关闭 reqwest 自动重试和重定向。307 回归确认 Location 目标收不到请求。 |
| 错误和重试 | `Client::chat` 在副本上关闭 stream。单次尝试先读完整 body，再按 HTTP 状态归类，截断的 400 归 `Transport`。公开 Chat 测试覆盖可重试、不可重试、耗尽、逐字一致的重发和调用方预设的第二套重试被覆盖。 |
| 退避与取消 | `Client::with_sleeper` 注入计时器。首个临时失败后等待 500ms，最多两次尝试。测试覆盖退避、等待响应头和已进入 body 读取时的取消。持有响应头的单测先将生产读取操作 poll 到 Pending，再取消并确认没有重发。 |

批 B 复用 crate 内的 `Client::send_json_once`、`Client::retry` 和 `ApiError::from_body`。开流后的 SSE 泵按批 B 计划使用独立预算，并验证 503 → 200 空流 → 503 → 200 正常流恰好 4 次 HTTP 请求。批 C 扩展附件 codec，批 D 复用单层 `Client::retry`。真实凭据下的在线验证随 M1.4 独立记录。

### 批 A 归档复评

复评验收提交为 `0febd64c6bb88725ab76d1f9e8ecaa3b59cc2bec`。本机 macOS 使用 Rust 1.90.0，工作区测试 331 项通过、0 项失败、2 项既有生成器测试忽略。格式检查、工作区严格 Clippy、DeepSeek 全目标 Clippy 和锁定构建通过。

Linux、macOS、Windows 原生 CI 均通过。Linux 的依赖审计和 musl 检查通过，Windows 原生构建通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45615265786/job/139208893310) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45615265786/job/139208893659) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45615265786/job/139208893546)

- `Client::with_options` 拒绝在 URL 中指定用户名或密码，返回 `Error::RequestConfig`，错误消息省略凭据。回环回归覆盖用户名和密码同时存在、仅用户名、仅密码三种情况，断言服务端收到零次请求。客户端使用 `api_key` 生成 Bearer 认证头。
- 等待响应头的取消测试使用持续监听的回环服务。服务记录首个完整请求后暂缓发送响应头。公开 `Client::chat` 返回 `Error::Cancelled` 后，测试解除暂停并断言服务共收到一次请求。

## M1.1 批 B 验收

批 B 以 `45a9b94` 为基线，验收提交为 `4299425ed24c1ad9675481370bba0193903c3644`。[执行计划快照](archive/m1-deepseek-batch-b/2026-11-25-m1-plan3-deepseek-batch-b.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0。格式检查、严格 Clippy、DeepSeek 全目标 Clippy、锁定构建和依赖图均通过。工作区测试 353 项通过、0 项失败、2 项既有生成器测试忽略。Cargo.lock 与基线一致。本机在线公告刷新遇到 TLS 错误，使用缓存运行 cargo-deny 0.20.2，四项审计通过。
- Linux、macOS、Windows 的原生任务均通过。Linux 的依赖审计和 musl 检查以及 Windows 原生构建均通过。Windows 首轮的既有 core 并发配置读写测试因读到 `Access is denied` 失败，在同一验收提交上单独复跑 Windows 后通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45757410090/job/139701147759) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45757410090/job/139701148584) · [Windows 复跑](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45757410090/job/139701146311) · [Windows 首轮日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45757410090/job/139699176087#step:7:277)

| 交付 | 契约与验收 |
| --- | --- |
| 流式入口 | `Client::chat_stream(&self, &ChatRequest, watch::Receiver<bool>)` 收到 2xx 响应头即可返回容量 16 的事件接收器。发送端在请求副本上开启流式并保留显式 Usage 选项。按 choice 顺序投递 reasoning、正文、工具调用片段。终态带最后一个非 null Usage 和最后一个非空 finish reason。 |
| 重试与取消 | 端点每次开流最多发两次，SSE 泵在首路尚未投递事件且读流失败或干净空流时最多重开一次。503 → 200 空流 → 503 → 200 正常流断言恰四次请求、请求体逐字相同。开流前取消返回 `Error::Cancelled`，开流后取消直接关闭并保留已入队事件。接收器丢弃会释放响应体。 |
| 请求准备与下游 | 调用方在续轮前使用 `strip_reasoning_content` 处理副本。两轮工具续轮验证保留和工具调用有关的 reasoning 和调用关联 ID。批 C 继续扩展同一编码入口，批 D 复用端点层重试，M2 负责 agent 接线。 |
| 行为偏差 | SSE 行的 1 MiB 限额计算原始行字节，LF 不计，CR 计入。JSON 解码前严格校验 UTF-8。错误哨兵消息最多 128 字节并回退到 UTF-8 边界，省略号另计。开流期间已收到永久错误状态但正文截断时保留状态。429 和 5xx 正文截断归传输错误。开流后主动取消直接关流。 |

## M1.1 批 C 验收

批 C 以 `74b554c` 为基线，验收实现提交为 `329e33a54f8440de0da2d4b0c5505dae0b22158d`。[执行计划快照](archive/m1-deepseek-batch-c/2026-12-01-m1-plan4-deepseek-batch-c.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0，工作区测试 378 项通过、0 项失败、2 项既有生成器用例忽略。格式检查、工作区严格 Clippy、DeepSeek 全目标严格 Clippy、锁定构建、依赖图检查通过，Cargo.lock 与基线一致。
- Linux、macOS、Windows 原生 CI 通过。Linux 的 musl 与依赖审计通过，Windows 原生构建通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086/job/142488422648) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086/job/142488422242) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086/job/142488422576)

| 交付 | 契约与验收 |
| --- | --- |
| 双形消息与图片解析 | Chat 和 ChatStream 共用出站 codec。纯文本保留原字节，附件依次发送正文、图片 URL、文件 ID。未知入站 part 类型跳过。图片无法加载或 loader 返回空 URL 时追加正文注记。 |
| Files API | `Client::upload_file` 使用带取消的单层重试，multipart 固定 purpose 在 file 之前，每次尝试重建并保留文件字节。成功响应映射页数和过期时间。无效成功响应归解码错误，重试无法保证服务端只处理一次。 |
| 文件解析 | `resolve_files` 在副本上使用有效 ID，按资产与归一化 purpose 缓存上传结果。同键并发解析合并成功上传，取消等待者不会终止其他调用，发起方取消后允许重新解析。元组键避免分隔符歧义，上传返回的已过期 ID 降级为正文注记。 |
| M2 接线 | 回环集成测试对同一份历史完成图片和文件解析后发送 Chat 与 ChatStream，验证只上传一次、两次聊天引用相同的 ID，并保留工具调用关联。真实资产库存储、提交时路由、计费和 agent 接线归 M2。 |

## M1.1 批 D 验收

批 D 以 `ce3d57f` 为基线，验收实现提交为 `699f4ee7717a331e4e1ea1d2420d1263e9a67da9`。[执行计划快照](archive/m1-deepseek-batch-d/2026-12-01-m1-plan5-deepseek-batch-d.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0，工作区测试 404 项通过、0 项失败、2 项既有生成器用例忽略。格式检查、工作区严格 Clippy、DeepSeek 全目标严格 Clippy、锁定构建和依赖图检查通过。Cargo 清单、锁文件和冻结资产与基线一致。
- Linux、macOS、Windows 原生 CI 通过。Linux 的 musl 与依赖审计通过，Windows 原生构建通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457/job/142636615058) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457/job/142636615575) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457/job/142636615569)

| 交付 | 契约与验收 |
| --- | --- |
| FIM | `Client::fim` 向 `/beta/completions` 发送非流式请求，缺省模型为 `deepseek-flash`，响应沿用 core 的 Usage 映射。回环用例覆盖固定请求字节、重试和永久 API 错误。 |
| Search | `Client::search` 校验 RFC 3339 语法和公历日期，保留时间戳原文及偏移。缺省与 null 统一为 `None`。闰秒仅校验秒字段，允许 `60`。无效时间戳归可重试的解码错误。 |
| ASR | `Client::asr` 上传 WAV 或 Ogg，预检 8 MiB 上限。WAV 的 120 秒预检仅在 `fmt ` 块及其所需的对齐填充完整时读取字节率，并按实际可用字节约束 `data` 长度。成功响应的 `duration_ms` 用于计费。 |
| TTS | `Client::tts` 按 Han 双倍规则预检 10,000 个计费字符上限，完整读取并原样返回 2xx 音频字节。空 2xx 产生 `Error::EmptyAudio` 并使用既有最多两次尝试的预算。回环用例覆盖空体恢复、重试耗尽和读 body 时取消。 |

真实凭据下的在线验证和工具端点专项超时复核归 M1.4。

## M1.2 批 E 首段验收

批 E 首段以 `efa5d52` 为基线，验收实现提交为 `0b26fdd0ca181d037011c021b315b57fdb4ad034`。[执行计划快照](archive/m1-llm-batch-e-openai/2026-12-01-m1-plan6-llm-batch-e-openai.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0。工作区测试 433 项通过、0 项失败、2 项既有生成器用例忽略。格式检查、工作区严格 Clippy、llm 全目标严格 Clippy、锁定构建及依赖图检查通过。调试构建和发布构建分别验证 `arbitrate/dev` 和 `arbitrate/<版本>` 请求头。Cargo.lock 仅为 `arbitrate-llm` 增加已有的 `serde` 和 `serde_json` 直接依赖关系。
- Linux、macOS、Windows 原生 CI 通过。Linux 的 musl 和依赖审计通过，Windows 原生构建通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527/job/143088985897) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527/job/143088986546) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527/job/143088986513)

| 交付 | 契约与验收 |
| --- | --- |
| Provider 接口 | `Provider` 可经 trait object 调用，`chat_stream` 返回带事件接收器的 future。启动失败由调用直接返回，已开流的致命错误通过终态 `ErrorEvent` 投递。通用事件包含正文增量、完整工具调用和带结束原因及计量的 `TurnDone`。 |
| OpenAI 请求与会话 | 向配置的完整 URL 发送带 Bearer 认证的 JSON POST，保留路径与查询参数。回环用例锁定请求字节，覆盖消息和工具映射、`stream: true`、`stream_options.include_usage: true`、零 `max_tokens` 和空工具列表的省略规则。`x-opencode-session` 由当前请求显式提供，空会话省略该请求头。 |
| 兼容端点与共享传输 | `CompatibleProvider` 返回配置的名称，并委托 OpenAI 编码、传输和解码。共享 `TransportClient` 禁用自动重试和 HTTP 重定向，此约束也适用于批 F 将复用的目录客户端。OpenAI 将非 2xx 直接映射为仅含状态码的 `HttpStatus`，收到响应头即可返回，无需等待或缓冲错误正文。 |
| 流式解码 | 正文按到达顺序投递，工具分片按 index 重组，终态包含最后一个非空结束原因及适用的 Usage。收到 `[DONE]` 或干净 EOF 后完成，读取失败投递 `ErrorEvent`。集合内的对象元素为 null 时产生解码错误。SSE 的 `data:` 负载在 JSON 解码前严格校验 UTF-8。原始行恰好 1 MiB 时允许，超限或无效负载编码归 `InvalidStream`，原始行字节计入 CR，排除 LF。 |
| 取消与背压 | 通道容量 16，普通事件最多占 15 格，预留 1 格投递终态。回环和单元用例覆盖等响应头、读流和普通事件发送阻塞期间的取消。开流后取消保留已排队事件，并以 `ErrorEvent(Cancelled)` 结束。丢弃接收器停止后台读取。 |

批 E 余下的 Anthropic 和 Gemini 适配器已于第二段完成验收。OpenCode 真实网关计费资格仍待 M1.4 验证。

## M1.2 批 E 第二段验收

批 E 第二段以 `6e5cefe3c6d1aedacb4803dd82265a696de724b2`（PR #6 合并提交）为基线，验收实现提交为 `92db3bcdede862e2e56d6f58fcc7b0bbfc2acab7`（包含 `31cb4cf` 共享 SSE 重构、`dbabc04` Anthropic 适配器、`8db62a2` Gemini 适配器与 `92db3bc` 评审修复）。[执行计划快照](archive/m1-llm-batch-e-anthropic-gemini/2026-12-02-m1-plan7-llm-batch-e-anthropic-gemini.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0（`1159e78c4 2025-09-14`）。工作区测试 455 项通过、0 项失败、2 项既有生成器用例忽略；`arbitrate-llm` 共 56 项测试通过（单元 8 项、`anthropic` 9 项、`compatible` 2 项、`gemini` 11 项、`http_fixture` 5 项、`openai` 20 项、`provider_interface` 1 项），覆盖全部四类 Provider 回归。格式检查、工作区严格 Clippy、llm 全目标严格 Clippy、锁定构建与依赖图双向隔离检查全部通过。`Cargo.lock`、`assets` 及其他 `Cargo.toml` 与基线一致，`crates/arbitrate-llm/Cargo.toml` 仅对现有 `serde_json` 启用 `raw_value`。
- Linux、macOS、Windows 原生 CI（[Run 46807120983](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983)）均 `completed / success`。Linux 的 `cargo-deny` 依赖审计与 musl 检查、Windows 原生构建均通过。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983/job/143207829950) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983/job/143207829398) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983/job/143207829764)

| 范围 | 验收记录 |
| --- | --- |
| 通用流 | 抽出共享 `sse.rs` 后 OpenAI（20 项）与 Compatible（2 项）及 `http_fixture`（5 项）全部回归通过。单元与回环用例验证 1 MiB 原始行上限（计 CR、排除 LF）、单次 HTTP、URL 脱敏、共享 `sse::decode_error` 诊断脱敏、取消、15+1 有界背压、接收器弃用断连，以及静默 EOF 收尾与取消竞争时取消优先（`decoder_cancellation_wins_during_silent_eof`）。 |
| Anthropic | `tests/anthropic.rs` 9 项通过：验证首条 `system` 提取与后续保留、连续 `tool` 消息合并为一条包含多个 `tool_result` 块的 `user` 消息、正数 `max_tokens` 校验、启用 `serde_json/raw_value` 保留工具输入长整数/高精度小数与固定请求字节、按 `content_block_stop` 顺序发射 `ToolCallDone`、保留最后一个非空原始 `stop_reason`、缓存计数固定 0、`message_stop` 终态与提前干净 EOF 静默关闭、`type: "error"` 显式错误帧立即断连并转脱敏终态 `ErrorEvent(InvalidStream)`，以及 `[DONE]` / 破损 JSON / 反射凭据解码错误脱敏（覆盖 `Display`、`Debug` 与错误链）与截断正文转终态 `ErrorEvent`。 |
| Gemini | `tests/gemini.rs` 11 项通过：验证裸模型 ID 校验与单层百分号编码、`key` 与 `alt=sse` 查询参数编码，以及在 HTTP 状态错误、传输/截断错误与 SSE 反射凭据解码错误中的全错误链脱敏。覆盖并发交错流的独立工具 ID（`gemini_0`、`gemini_1`）、最近一次 `usageMetadata` 整体替换与结束原因归一化（`tool_calls` / `length` / `stop`）、暂停 EOF 前不提前终止以及正文截断产生 `ErrorEvent(Transport)`。 |
| 偏差 | Anthropic 空历史编码为 `messages: []`（替代上游 Go nil 切片的 `null`）、发请求前前置校验正数 `max_tokens`，并将 `type: "error"` 显式 SSE 错误帧转为脱敏终态 `ErrorEvent(InvalidStream)`（替代固定上游忽略该帧并静默关闭的行为，同时保留提前干净 EOF 静默关闭语义）；Gemini 回放工具调用时将 `args: null` 归一为 `{}`（区别于固定上游 Go 的 `json.Unmarshal` 行为）、空 assistant 显式发送 `{"text":""}`、正文截断归 `ErrorEvent(Transport)`（区分干净 EOF 与读流失败）；非 2xx HTTP 状态仅返回状态码且不读取错误正文，Anthropic 与 Gemini 的 SSE 解码错误均经共享 `sse::decode_error` 仅保留错误类别与行列以防止服务端回显凭据经诊断信息泄露。OpenCode 真实网关计费资格仍待 M1.4 独立记录。 |

## M1.3 批 F OpenCode 目录验收

批 F 以 `00fd800be0cab496485039caa4b1ae09b5cb0f0f`（PR #7 合并提交）为基线，验收实现提交为 `5552f374dff178adef152173b42a107005784339`（包含 `47aa7a8` 快照与内置基线、`513ccd8` wire 解析与标签、`49f6bf6` 鉴权 GET 与脱敏、`f8038bf` 原子磁盘缓存与开关、`29eee5c` 单进程 `Catalogue` 发布者与 `5552f37` 评审修复），功能分支为 `feat/m1-opencatalog-batch-f`。[执行计划快照](archive/m1-opencatalog-batch-f/2026-12-02-m1-plan8-opencatalog-batch-f.md)

- 本机 `aarch64-apple-darwin` 使用 Rust 1.90.0（`1159e78c4 2025-09-14`）。全工作区测试 478 项通过、0 项失败、2 项既有显式生成器用例忽略；`arbitrate-llm` 共 79 项通过（含批 F 新增 23 项：`fetch` 单元 1 项、`cache` 单元 7 项、`opencatalog_baseline` 2 项、`opencatalog_parse` 4 项、`opencatalog_fetch` 8 项、`opencatalog_lifecycle` 1 项），`arbitrate-core` 全量回归、依赖图检查、四 Provider 回归与锁定成本回归全部通过。格式检查、全工作区严格 Clippy、llm 全目标严格 Clippy 和锁定构建均通过。`Cargo.lock`、`assets` 及其他 `Cargo.toml` 与基线零差异，`crates/arbitrate-llm/Cargo.toml` 仅为已有直接依赖 `serde_json` 增开 `float_roundtrip` 特性，`crates/arbitrate-core` 改动仅限于 `pricing::embedded_rate` 和 `budget::embedded_limit` 两处编译表只读访问。
- Linux、macOS、Windows 原生 CI（[Run 46842485626](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626)）均 `completed / success`。Linux 的 `cargo-deny` 依赖审计与 musl 检查、Windows 原生构建及并发缓存替换测试均通过。Linux 首轮因既有 `anthropic_error_event_is_terminal_and_redacted` 断连时序偶发失败，在同一实现提交上单独复跑 Linux 后通过，且同提交 PR CI（[Run 46842495552](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842495552)）三平台一次通过。[Linux 复跑](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143329102959) · [Linux 首轮日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143326334034) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143329105225) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143329106877)

| 检查项 | 验收证据 |
| --- | --- |
| HTTP 请求与错误 | `opencatalog_fetch` 8 项与 `fetch` 单元 1 项通过：默认使用 `DEFAULT_MODELS_URL` 与 5 秒超时；验证单次 keyed `GET /models`、产品 `User-Agent`、`Accept: application/json` 与 `Authorization: Bearer <key>`；发请求前仅接受 `is_ascii_graphic()` 凭据（拒绝空白、控制字符、DEL 与非 ASCII/替换字符）并校验 http(s) 且不含凭据/查询/片段的 base URL；覆盖响应头与正文读取两类超时；成功响应体严格执行 1 MiB 字节预算（即便前段已是合法 JSON，超限 1 字节也归 `BodyTooLarge`）；非 2xx 错误前缀限制 512 字节并在有损 UTF-8 解码后的最终文本上执行脱敏：原始与 JSON/Unicode 转义凭据（含 `\uXXXX`、代理对、未知或不完整转义提前截断）截断于凭据之前，检测到百分号编码（含经 JSON 转义还原出的 `%XX` 或截断尾部的 `%`/`%X`）时保守省略正文，未截断正文保留正常尾部不误删；传输错误剥离 URL、解码错误仅保留类别与行列。 |
| 归并与时间 | `opencatalog_baseline` 2 项与 `opencatalog_parse` 4 项通过：解析前先校验整个响应体 UTF-8（拦截 `IgnoredAny` 等未知字段中的非法字节）；按 `type == "chat"` 与 `api.chat-completions` 过滤，费率按 `max(1.0, 目录倍率)` 缩放并拒绝非有限/溢出费率，重复 ID 采用去重稳定序与合并后置顶规则，按标量边界截断显示名称并拼装上下文窗口标签；`Snapshot::fresh`（严格 `< 24h`）与 `Snapshot::usable`（非空且严格 `< 7d`）均拒绝未来时间戳；`embedded()` 直接读取 `pricing::embedded_rate` 与 `budget::embedded_limit` 静态编译表，不受运行时覆盖影响。 |
| 缓存 | `opencatalog::cache::tests` 7 项通过：Rust 私有 JSON 缓存采用 Unix 秒 `fetched_at`，启用 `serde_json/float_roundtrip` 保证非整数费率（如 `0.0012 * 1.2`）磁盘往返精确一致；`save_cached` 在创建目录与临时文件前以与 `load_cached` 共享的 `is_valid_snapshot` 校验非空且费率全有限，失败时不触碰旧文件；经同目录 `{name}.{pid}.{counter}.tmp`（PID + 原子计数器，`create_new(true)` 独占创建）临时文件原子替换并在 Windows 上对短暂句柄占用（`PermissionDenied` / `os error 32`）执行有界重试；覆盖缺失/损坏/空文件/写失败清理、并发替换一致性与 `SEEK_OPENCODE_CATALOG` 禁用开关（仅识别归一化 `0` / `false` / `off` / `no`）。 |
| 生效与回落 | `opencatalog_lifecycle` 1 项通过：单进程全局 `Catalogue` 发布者共享所有句柄与克隆；保护 `deepseek-flash`、`deepseek-v4-pro`、`glm-5.3` 三个一等模型不受目录覆盖；空快照拒绝安装并保留当前状态；非空有效快照过滤后清空旧覆盖表并过滤非法/非有限费率与非正上下文；已记录的历史成本锁定不变，后续记账读取新费率；并发 `refresh` 串行化发布与写盘且在写盘前释放读锁；抓取失败保留内存快照、覆盖表与磁盘缓存，磁盘写失败不影响已发布内存状态。 |
| 阶段边界 | M2/M3 接线仍按阶段规格推进，不在本批引入 CLI/TUI/Agent 接线。真实 OpenCode 网关计费资格与工具端点在线实测按 M1.4 手动门控记录。 |

与固定上游参照的行为差异登记：

- **保护集补全**：安装目录覆盖表时统一保护 `deepseek-flash`、`deepseek-v4-pro`、`glm-5.3` 三个一等模型，禁止远端目录覆盖其内置费率与上下文限额。
- **严格成功体上限与整体验证**：成功响应严格执行 1 MiB 字节上限（不因前缀已是合法 JSON 而放行尾部超限字节）；解析前先对完整响应体做 UTF-8 校验，确保未知字段或被 `IgnoredAny` 跳过字段中的无效 UTF-8 也返回 `CatalogError::Decode`。
- **凭据校验与脱敏诊断**：发请求前要求裁剪后的 `api_key` 全部为 `is_ascii_graphic()`；传输错误调用 `without_url()`，解码错误仅保留 `Category` 与行列；非 2xx 错误前缀限制 512 字节且回退到完整 UTF-8 标量边界，在有损 UTF-8 解码后的最终文本上检查原始/JSON 与 `\uXXXX`（含代理对）转义凭据，遇到未知或不完整转义提前截断并检查尾部前缀，检测到百分号编码（含经 JSON 转义还原的 `%XX` 与截断尾部 `%`/`%X`）时省略正文，同时避免误伤未截断的正常短错误文本。
- **自有 Unix 秒缓存与精确往返**：缓存使用 Rust 私有 Unix 秒 `fetched_at` 格式，不兼容旧 Go 缓存文件；启用 `serde_json/float_roundtrip` 与上游 Go `encoding/json` 的精确 `f64` 往返语义保持一致；读写两端共用 `is_valid_snapshot`（非空且费率全有限），写入失败不会覆盖既有缓存；同目录独占临时文件按 `{name}.{pid}.{counter}.tmp` 命名，Windows 替换路径对短暂共享冲突提供有界重试。
- **时间边界与静态编译表**：`fresh` / `usable` 经 `checked_sub` 明确拒绝未来时间戳；`embedded()` 通过 `pricing::embedded_rate` 与 `budget::embedded_limit` 读取真正的静态编译表，与运行时覆盖解耦。
- **单进程发布者**：`Catalogue` 以进程级 `LazyLock<Arc<CatalogueInner>>` 保证任意构造实例共享单一发布者与发布顺序，并持有 `publish` 锁序列化写盘同时提前释放 `snapshot` 写锁以免阻塞并发读。
