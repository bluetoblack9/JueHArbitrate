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

## M1.4 阶段验收与签收

M1.4 以 `bef97c72aec2da6f07547eebeed37a4ee5899f11`（PR #8 合并提交）为基线，功能分支为 `feat/m1-stage-acceptance`，冻结实现提交为 `d9b5066560a5da520653d103affd765f7315ca6a`（包含 `beab795` 修复回环 SSE 写端断连竞争、`9c89664` DeepSeek 工具端点专项超时、`defcd10` 跨 Provider 请求序列化确定性与 `d9b5066` 手动双门控在线冒烟测试入口）。[M1.4 交付归档](archive/m1-stage-acceptance/README.md) · [执行计划快照](archive/m1-stage-acceptance/2026-12-02-m1-plan9-stage-acceptance.md)

- **本机验证（`aarch64-apple-darwin` / Rust `1.90.0 (1159e78c4 2025-09-14)`）**：
  - `git diff --exit-code bef97c72aec2da6f07547eebeed37a4ee5899f11 d9b5066560a5da520653d103affd765f7315ca6a -- Cargo.lock assets ':(glob)**/Cargo.toml' crates/arbitrate-core` 通过（零差异）。
  - `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo build --workspace --locked` 全部通过。
  - `cargo test --workspace --locked`：73 个测试套件共 **488 passed / 0 failed / 5 ignored**（既有 2 个显式 fixture/Han 生成器 + M1.4 新增 3 个手动双门控在线冒烟）。
  - `cargo test -p arbitrate-llm --release --locked --test http_fixture --test opencatalog_fetch`：13 passed / 0 failed，验证 `--release` 产品 UA `arbitrate/0.1.0`。
- **三平台原生 CI（[Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298)，`headSha = d9b5066560a5da520653d103affd765f7315ca6a`）**：
  - `test (ubuntu-latest)`：`completed / success`（含 `cargo-deny` 依赖审计与 `musl` 检查）— [Linux job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145787)
  - `test (macos-latest)`：`completed / success` — [macOS job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145923)
  - `test (windows-latest)`：`completed / success`（含 `Windows build`）— [Windows job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298/job/143492145408)

### M1.0–M1.4 全批次验收汇总

| 批次 | 范围 | 验收实现 SHA | PR / 合并提交 | 三平台原生 CI |
| --- | --- | --- | --- | --- |
| M1.0 | 共享领域类型、传输/mock 底座、`cargo-deny` 与 Han 表 | `eb2f243a7cf3e244e91712abfc0ffe69b944910e`（复评定稿；初版 `c735b50`） | `dd4bfd4`（基线） | [Run 45556651228](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45556651228) · [复评 Run 45564046570](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45564046570) |
| M1.1 批 A | DeepSeek 基础 `wire` / `client` / `retry` | `0febd64c6bb88725ab76d1f9e8ecaa3b59cc2bec`（复评定稿；初版 `3471226`） | PR #1（`45a9b94`） | [Run 45603344276](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45603344276) · [复评 Run 45615265786](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45615265786) |
| M1.1 批 B | DeepSeek `chat_stream` SSE、双层重试泵与 `strip_reasoning_content` | `4299425ed24c1ad9675481370bba0193903c3644` | PR #2（`637fa11`） | [Run 45757410090](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/45757410090) |
| M1.1 批 C | DeepSeek 多模态双形 codec、Files API 与 `FileResolver` | `329e33a54f8440de0da2d4b0c5505dae0b22158d` | PR #4（`ce3d57f`） | [Run 46602927086](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086) |
| M1.1 批 D | DeepSeek 工具 API 族（FIM / Search / ASR / TTS） | `699f4ee7717a331e4e1ea1d2420d1263e9a67da9` | PR #5（`efa5d52`） | [Run 46645811457](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457) |
| M1.2 批 E（首段） | `Provider` 接口、共享传输、OpenAI 与 Compatible 适配器 | `0b26fdd0ca181d037011c021b315b57fdb4ad034` | PR #6（`6e5cefe`） | [Run 46772387527](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46772387527) |
| M1.2 批 E（二段） | 共享 SSE 解码、Anthropic 与 Gemini 适配器 | `92db3bcdede862e2e56d6f58fcc7b0bbfc2acab7` | PR #7（`00fd800`） | [Run 46807120983](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46807120983) |
| M1.3 批 F | OpenCode Go 模型目录、缓存与单进程 `Catalogue` 发布者 | `5552f374dff178adef152173b42a107005784339`（复评定稿；初版 `29eee5c`） | PR #8（`bef97c7`） | [Run 46842485626](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626) · [PR Run 46842495552](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842495552) |
| M1.4 签收 | 回环断连竞态修复、工具超时、序列化确定性、手动冒烟入口与阶段归档 | `d9b5066560a5da520653d103affd765f7315ca6a` | PR 待创建 | [Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298) |

### M1.4 阶段验收清单映射（16 项）

对照父级规格 `plans/m1-providers.md` §2「M1.4 阶段验收」共 16 项判据：前 15 项（全部代码、测试与三平台原生 CI 门禁）已验证通过；第 16 项的偏差总表与契约证据已就绪，仓库外父级文档回写保留为「待办（合并后完成）」。

| # | 状态 | 验收判据摘要 | 实际用例与验证命令 |
| --- | --- | --- | --- |
| 1 | 通过 | M1.0 共享领域样例与两端 wire 映射、M0 `Usage` 复用 | `provider_messages.rs`（`tool_result_keeps_association_and_history_owns_attachments`、`response_keeps_alternatives_and_existing_usage`）、`types.rs`（`serde_wire_field_names`、`add_assign_sums_all_fields`）、`deepseek/tests/wire.rs`、`llm/tests/{openai,anthropic,gemini}.rs`；命令：`cargo test -p arbitrate-core --locked --test provider_messages --test types && cargo test -p arbitrate-deepseek --locked --test wire && cargo test -p arbitrate-llm --locked --test openai --test anthropic --test gemini` |
| 2 | 通过 | 协议 mock 复用、头/二进制/multipart/2xx 断流、可推进可取消退避与写端断连通知 | `tests/mock_http_selftest.rs`（7 项，含 `sse_until_disconnect_reports_disconnect_during_chunk_writes`）、`deepseek/tests/http_fixture.rs`（`records_multipart_order_headers_and_binary_payload`、`does_not_send_again_before_the_production_retry_delay`、`cancelling_retry_does_not_wait_for_the_clock_or_send_again`）、`llm/tests/http_fixture.rs`（`reads_binary_response_without_authorization`、`truncated_body_is_an_error_after_success_headers`、`paused_sse_yields_the_first_event_before_releasing_eof`）、`deepseek/tests/chat.rs`（`second_attempt_waits_for_five_hundred_virtual_milliseconds`、`cancellation_stops_backoff_at_zero_virtual_time`）、`deepseek/tests/stream.rs`（`each_backoff_waits_until_500ms_and_can_be_cancelled_at_zero`）；命令：`cargo test --locked --test mock_http_selftest && cargo test -p arbitrate-deepseek --locked --test http_fixture --test chat --test stream && cargo test -p arbitrate-llm --locked --test http_fixture` |
| 3 | 通过 | DeepSeek 全端点（Chat/ChatStream/FIM/UploadFile/Search/ASR/TTS）、SSE 边界、错误/超时/重试 | `deepseek/tests/chat.rs`、`stream.rs`、`fim.rs`、`files.rs`、`search.rs`、`asr.rs`、`tts.rs`、`tool_timeouts.rs`（`tool_endpoints_exhaust_two_attempts_on_header_timeout`、`tool_endpoints_recover_on_second_attempt_after_header_timeout`、`tool_endpoints_timeout_during_stalled_body_read`）；命令：`cargo test -p arbitrate-deepseek --locked` |
| 4 | 通过 | 重试语义、双层独立预算（503→200 空流→503→200 恰 4 次 HTTP）、JSON 字节一致与 multipart 载荷一致 | `chat.rs`（`transient_failures_retry_once_with_identical_json`、`retry_exhaustion_reports_last_error_and_attempt_count`、`permanent_errors_keep_status_without_attempt_annotation`）、`stream.rs`（`open_and_pump_retry_budgets_are_independent`、`every_emitted_delta_kind_prevents_reopen_after_a_failure`、`eventless_stream_can_reopen_once_and_keeps_the_successful_usage`、`cancellation_before_and_during_open_ends_without_retry`）、`files.rs`（`retries_multipart_with_purpose_before_the_unmodified_file_bytes`、`cancelling_the_retry_delay_returns_a_bare_cancelled_error`）、`asr.rs`（`retries_the_same_single_file_for_both_container_names`）、`tool_timeouts.rs`（`tool_endpoints_recover_on_second_attempt_after_header_timeout`）；命令：`cargo test -p arbitrate-deepseek --locked --test chat --test stream --test files --test asr --test tool_timeouts` |
| 5 | 通过 | 三类消息 reasoning 条件保留/清除、`predicted_next` 清除与副本语义 | `stream.rs`（`strip_preserves_only_tool_call_reasoning_and_keeps_input`、`tool_rounds_replay_only_reasoning_tied_to_calls`）、`deepseek/tests/wire_determinism.rs`（`deepseek_chat_request_encoding_matches_fixed_golden_bytes`）；命令：`cargo test -p arbitrate-deepseek --locked --test stream --test wire_determinism` |
| 6 | 通过 | mock server 完整工具续轮、reasoning 回传、附件 content 数组与 cache 元数据字段名 | `stream.rs`（`tool_rounds_replay_only_reasoning_tied_to_calls`）、`chat.rs`（`chat_sends_and_decodes_content_parts`）、`resolve.rs`（`resolved_history_sends_the_same_file_id_to_chat_and_chat_stream`）、`wire_determinism.rs`（`deepseek_all_json_endpoints_send_exact_golden_bytes_across_fresh_clients`）；命令：`cargo test -p arbitrate-deepseek --locked --test stream --test chat --test resolve --test wire_determinism` |
| 7 | 通过 | vision/files 双形 codec、Asset-only 报错、降级注记、`FileResolver` 过期/缓存/purpose 隔离/并发与 `Without*` | `vision.rs`（`native_vision_is_an_exact_model_allow_list`、`resolution_passes_urls_through_and_degrades_missing_assets_without_mutation`、`an_empty_loaded_url_degrades_to_a_note`）、`stream.rs`（`chat_stream_rejects_asset_only_attachments_without_sending_requests`）、`resolve.rs`（`resolves_expired_and_coalesces_concurrent_uploads_by_asset_and_purpose`、`missing_resolver_keeps_live_ids_and_annotates_missing_parts`、`failed_upload_leaves_note_and_does_not_poison_cache`、`a_pending_upload_does_not_block_another_purpose`、`unusable_file_references_are_removed_with_ordered_notes`）；命令：`cargo test -p arbitrate-deepseek --locked --test vision --test wire --test resolve --test stream` |
| 8 | 通过 | Files multipart `purpose` 先于 `file` 原始 part 流、五项前置校验与 2xx 计费边界 | `files.rs`（`retries_multipart_with_purpose_before_the_unmodified_file_bytes`、`rejects_invalid_uploads_before_sending`、`a_client_error_preserves_the_api_error_and_skips_retry`、`accepts_the_exact_upload_limit_before_checking_cancellation`、`rate_limit_is_retried_and_omitted_metadata_defaults`）；命令：`cargo test -p arbitrate-deepseek --locked --test files` |
| 9 | 通过 | ASR WAV chunk 遍历/magic/Ogg 免预检；TTS 完整 Unicode 17.0.0 `Script=Han` 表、10,000 边界、voice/format 闭集与原始字节响应 | `asr.rs`（`enforces_byte_and_exact_duration_limits_before_sending`、`sends_exact_boundary_and_defers_indeterminate_duration_to_the_server`）、`tts.rs`（`sends_verbatim_text_and_omits_default_options`、`enforces_billing_character_limits_and_closed_voice_and_format_sets`、`empty_success_can_recover_with_the_same_request`、`two_empty_success_bodies_exhaust_the_retry_budget`）、`deepseek/src/han.rs` 单元、`tests/fixture_manifest.rs`（`manifest_covers_all_fixtures_with_correct_digests`）；命令：`cargo test -p arbitrate-deepseek --locked --lib han && cargo test -p arbitrate-deepseek --locked --test asr --test tts && cargo test --locked --test fixture_manifest` |
| 10 | 通过 | LLM 四 Provider 字段映射、SSE 事件机、终态关流、Anthropic 静默 EOF 与 `max_tokens` 正数校验、Gemini 单流合成 ID 与 finish 归一化 | `provider_interface.rs`（`dyn_provider_exposes_stream_and_startup_error`）、`openai.rs`（`request_wire_and_session_headers`、`assembles_text_ordered_tools_and_latest_usage`、`refuses_http_errors_without_resending_or_echoing_body`、`malformed_json_and_nonobject_frames_end_with_decode_error`）、`compatible.rs`、`anthropic.rs`（`anthropic_request_wire`、`anthropic_startup_errors`、`anthropic_stream_orders_events`、`anthropic_clean_eof_is_silent`、`anthropic_error_event_is_terminal_and_redacted`）、`gemini.rs`（`gemini_request_matches_wire_fixture`、`gemini_interleaved_requests_have_independent_ids`、`gemini_clean_eof_maps_reason_and_omits_unused_request_fields`、`gemini_ignores_null_candidate_and_part_entries`）、`llm/src/sse.rs` 与 `llm/src/openai/wire.rs` 单元；命令：`cargo test -p arbitrate-llm --locked --lib --test provider_interface --test openai --test compatible --test anthropic --test gemini` |
| 11 | 通过 | OpenCode lane 产品 UA（debug/release）与 `x-opencode-session` 注入/缺席；在线计费资格显式登记 | `http_fixture.rs`（`openai_preserves_full_endpoints_and_only_sends_nonempty_session`）、`openai.rs`（`request_wire_and_session_headers`）、`llm/tests/wire_determinism.rs`（`all_four_llm_providers_match_golden_bytes_and_session_header_rules`）、`opencatalog_fetch.rs`（`sends_a_single_authenticated_get_with_catalog_headers`）、`opencode_smoke_manual.rs`（`opencode_smoke_enforces_release_ua_paid_catalog_model_and_controlled_logs`）；命令：`cargo test -p arbitrate-llm --release --locked --test http_fixture --test opencatalog_fetch && cargo test -p arbitrate-llm --locked --test openai --test wire_determinism --test opencode_smoke_manual` |
| 12 | 通过 | `opencatalog` 全流程、三成员保护集、整体替换/清空、零模型保旧、精确浮点往返与刷新失败保旧 | `opencatalog_baseline.rs`（2 项）、`opencatalog_parse.rs`（4 项）、`opencatalog_fetch.rs`（8 项）、`opencatalog_lifecycle.rs`（`installs_replaces_and_refreshes_a_single_publisher`）、`llm/src/opencatalog/{fetch,cache}.rs` 单元（8 项，含 `cache_preserves_normalized_rates_exactly`）；命令：`cargo test -p arbitrate-llm --locked --lib opencatalog && cargo test -p arbitrate-llm --locked --test opencatalog_baseline --test opencatalog_parse --test opencatalog_fetch --test opencatalog_lifecycle` |
| 13 | 通过 | 固定输入下跨调用与独立客户端请求序列化确定性（黄金字节与键序固定） | `deepseek/tests/wire_determinism.rs`（`deepseek_chat_request_encoding_matches_fixed_golden_bytes`、`deepseek_all_json_endpoints_send_exact_golden_bytes_across_fresh_clients`）、`llm/tests/wire_determinism.rs`（`all_four_llm_providers_match_golden_bytes_and_session_header_rules`）；命令：`cargo test -p arbitrate-deepseek --locked --test wire_determinism && cargo test -p arbitrate-llm --locked --test wire_determinism` |
| 14 | 通过 | Rust 1.90 `--locked` 构建、`cargo deny --workspace --locked check` 与依赖图隔离（deepseek/llm 仅依赖 core） | `tests/dependency_graph.rs`（6 项，含 `real_workspace_obey_allow_list`、`synthetic_direct_violations`、`synthetic_indirect_only_violation`）、`tests/workspace_meta.rs`（2 项）与 Linux CI `Audit workspace dependencies`；命令：`cargo build --workspace --locked && cargo test --locked --test dependency_graph --test workspace_meta` |
| 15 | 通过 | 三平台原生 CI 全绿（fmt/clippy/test `--workspace --locked` + Linux `musl` + Windows build）；冒烟永不进 CI | [Run 46890265298](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46890265298) 与 `smoke_manual.rs`（`deepseek_smoke_requires_exact_flag_and_non_empty_api_key`）、`opencode_smoke_manual.rs`（`opencode_smoke_enforces_release_ua_paid_catalog_model_and_controlled_logs`）；命令：`cargo fmt --check --all && cargo clippy --workspace --locked -- -D warnings && cargo test --workspace --locked` |
| 16 | 待办（合并后完成父级回写） | 偏差总表与契约评审通过；契约变更回写 M0 §3 与总纲 | 本文件「M1 行为偏差与技术映射评审总表」与「供 M2 消费的冻结接口清单」已就绪；仓库外父级文档（`../plans/m1-providers.md`、`../plans/m0-scaffold-core.md`、`../seek-rust-rewrite-plan.md`）按计划 Task 5 步骤 5 于本 PR 合并后回写 |

### M1 行为偏差与技术映射评审总表

覆盖父级规格 `plans/m1-providers.md` §4 全部 13 条 Rust 映射与偏差，以及 M1.1–M1.3 实施阶段登记的强化偏差：

| 编号 | 主题（对应父级 §4） | Rust 实际行为与上游参照差异 | 验收依据 |
| --- | --- | --- | --- |
| D-01 | 哨兵错误截断（§4 `truncate`） | `stream_error:` / `decode_error:` 消息上限 ≤128 UTF-8 字节并退至合法字符边界，`…` 计在 128 字节之外（上游 Go 字节切片可能劈裂 UTF-8） | `deepseek/tests/stream.rs`（`reopen_failure_terminates_the_channel_using_the_first_usage`） |
| D-02 | SSE 行上限、UTF-8 与按 Provider 区分的 `null` 集合项（§4 `bufio.Scanner 1MiB`） | 原始行上限 1 MiB（计入 CR、排除 LF）；有效 `data:` 负载在 JSON 解码前严格校验 UTF-8。集合内 `null` 项与顶层 `null` 按 Provider 实际契约区分：**OpenAI** 接受顶层 `data: null` 与可选字段 `null`，但拒绝对象集合中的 `null` 项（`choices: [null]`、`tool_calls: [null]` 返回 `ProviderError::Decode`）；**Gemini** 接受顶层 `data: null` 并跳过 `candidates` / `parts` 数组中的 `null` 项；**Anthropic** 忽略顶层 `data: null`（无事件输出），对畸形 JSON 及其他非对象帧返回脱敏 `ProviderError::Decode`；**OpenCode 目录** 跳过 `data` / `multipliers` / `modalities.input` 中的 `null` 项 | `deepseek/tests/stream.rs`、`llm/src/sse.rs`、`llm/src/openai/wire.rs`（`rejects_arrays_and_null_collection_entries_in_object_positions`、`accepts_null_optional_fields_and_defaults_missing_tool_index_to_zero`）、`llm/tests/gemini.rs`（`gemini_ignores_null_candidate_and_part_entries`）、`llm/src/anthropic/stream.rs`、`llm/tests/anthropic.rs`、`llm/tests/opencatalog_parse.rs` |
| D-03 | 流通道、取消与传输截断（§4 `goroutine + chan`） | 采用 `tokio::sync::mpsc`（容量 16；LLM 为 15+1 有界背压预留终态槽）与 `watch::Receiver<bool>` 取消。DeepSeek 开流后主动取消直接关流，4xx 永久状态正文截断保留状态，429/5xx 截断归传输错误；LLM 非 2xx 状态收到响应头即返回 `HttpStatus`（不读错误正文） | `deepseek/tests/{chat,stream}.rs`、`llm/tests/{openai,anthropic,gemini}.rs`（含背压取消与弃用断连用例） |
| D-04 | 重试计数后缀与无注释取消（§4 `retryCall`） | 异步单层重试助手 + 可注入 `sleeper`（默认 500ms），耗尽错误原样保留 `(after N attempts)` 注释（N 为本层尝试数 ≤2）；主动取消直接返回 `Error::Cancelled`，不附尝试计数 | `deepseek/tests/chat.rs`（`retry_exhaustion_reports_last_error_and_attempt_count`、`second_attempt_waits_for_five_hundred_virtual_milliseconds`、`cancellation_stops_backoff_at_zero_virtual_time`）、`deepseek/tests/files.rs`（`cancelling_the_retry_delay_returns_a_bare_cancelled_error`） |
| D-05 | 条件 reasoning 深克隆副本（§4 `StripReasoningContent`） | `strip_reasoning_content` 返回深克隆副本（原历史不可变，由 Rust 所有权保证）；始终清除 `predicted_next`，仅带 `tool_calls` 的 assistant 保留 `reasoning_content` | `deepseek/tests/stream.rs`（`strip_preserves_only_tool_call_reasoning_and_keeps_input`、`tool_rounds_replay_only_reasoning_tied_to_calls`） |
| D-06 | 确定性 Serde 键序（§4 `json.Marshal`） | 各 Provider 使用固定字段序的 `serde` 结构体与 `BTreeMap` 语义，固定输入跨调用与跨独立客户端产出逐字节一致的请求体（键序可与 Go 不同，满足前缀缓存稳定性） | `deepseek/tests/wire_determinism.rs`、`llm/tests/wire_determinism.rs` |
| D-07 | 凭据安全与诊断脱敏（§4 `reqwest URL 脱敏`） | 拒绝 URL 内嵌用户名/密码；传输错误剥离 URL；Anthropic/Gemini SSE 解码错误经共享 `sse::decode_error` 仅保留类别与行列；OpenCode 目录客户端前置要求 `is_ascii_graphic()` key，错误前缀在有损 UTF-8 解码后脱敏原始/JSON/`\uXXXX`/未知转义与百分号编码 | `deepseek/tests/chat.rs`（`custom_base_rejects_url_credentials_without_sending_a_request`）、`llm/tests/{openai,anthropic,gemini,opencatalog_fetch}.rs` |
| D-08 | 短临界区锁与无跨 `.await` 持锁（§4 `sync.Mutex/RWMutex`） | `FileResolver` 进程级传输缓存与单进程 `Catalogue` 均采用 `std::sync::Mutex`/`RwLock` 短临界区且锁内无 `.await`；`Catalogue::publish` 在写磁盘缓存前释放 `snapshot` 写锁，同时持有 `publish` 锁保证并发刷新落盘有序 | `deepseek/tests/resolve.rs`（`resolves_expired_and_coalesces_concurrent_uploads_by_asset_and_purpose`）、`llm/tests/opencatalog_lifecycle.rs`（`installs_replaces_and_refreshes_a_single_publisher`） |
| D-09 | Multipart 字段顺序与重试重建（§4 `multipart.Writer`） | Files API 构造 multipart 保证 `purpose` 字段严格先于 `file`，每次重试重建载荷保持字段序、元数据与原始文件字节一致（允许 boundary 变化）；ASR 单字段 `file` 重试同校验 | `deepseek/tests/files.rs`（`retries_multipart_with_purpose_before_the_unmodified_file_bytes`）、`deepseek/tests/{asr,tool_timeouts}.rs` |
| D-10 | Anthropic `max_tokens` 与显式错误帧（§4 `anthropic max_tokens`） | 空历史编码为 `messages: []`（非 `null`）；发请求前强制校验 `max_tokens > 0`；将 `type: "error"` SSE 帧转为脱敏终态 `ErrorEvent(InvalidStream)` 并立即断连，同时保留提前干净 EOF 静默关闭 | `llm/tests/anthropic.rs`（`anthropic_startup_errors`、`anthropic_clean_eof_is_silent`、`anthropic_error_event_is_terminal_and_redacted`） |
| D-11 | Gemini 工具参数与正文截断 | 回放工具调用时将 `args: null` 归一为 `{}`；空 assistant 显式发 `{"text":""}`；正文截断产生 `ErrorEvent(Transport)` 与干净 EOF 区分 | `llm/tests/gemini.rs`（`gemini_request_matches_wire_fixture`、`gemini_truncation_ends_with_transport_error`） |
| D-12 | Unicode 17.0.0 `Script=Han` 静态表（§4 `unicode.Han`） | 使用仓库内固定 Unicode 17.0.0 `Scripts.txt` 生成完整 `Script=Han` 区间表（非 CJK 区块近似），与 Go 内置版本可能存在少量码点分歧，以线上账单为准 | `deepseek/src/han.rs`、`deepseek/tests/tts.rs`、`tests/fixture_manifest.rs` |
| D-13 | OpenCode 目录保护集、严格体上限与自有缓存（§4 `directLaneIDs`） | 安装层保护 `{deepseek-flash, deepseek-v4-pro, glm-5.3}` 全集（补全上游漏掉的 `deepseek-flash`）；严格 1 MiB 响应体上限；解析前整体验证 UTF-8；Unix 秒 `fetched_at` 私有 JSON 缓存并拒绝未来时间；启用 `serde_json/float_roundtrip` 对齐 Go 精确 `f64` 往返；写前 `is_valid_snapshot` 校验与 `{name}.{pid}.{counter}.tmp` 独占替换（Windows 共享冲突重试）；`embedded()` 直读静态编译表 | `llm/tests/opencatalog_{baseline,parse,fetch,lifecycle}.rs`、`llm/src/opencatalog/cache.rs` |
| D-14 | 产品 User-Agent 与在线门控（§4 `debug.ReadBuildInfo UA`） | 编译期注入 `CARGO_PKG_VERSION`：`arbitrate/dev`（debug）与 `arbitrate/0.1.0`（release）；`x-opencode-session` 协议头原样保留；OpenCode 网关计费资格与 DeepSeek 真实端点冒烟单列手工门控 | `llm/tests/{http_fixture,opencatalog_fetch,opencode_smoke_manual}.rs`、`deepseek/tests/smoke_manual.rs` |

### 手工在线门控分项状态（8 项）

本轮自动化验收未注入真实外部 API 凭据，8 项手工门控全部如实登记为 **未运行（未验证）**，不声称在线端点或 OpenCode 网关计费资格已确认。持有真实凭据时按 [执行计划快照](archive/m1-stage-acceptance/2026-12-02-m1-plan9-stage-acceptance.md) Task 4 标准命令手动执行并回填证据。

| # | 门控项 | 手动测试入口 | 本轮状态 | 应记录实测证据 | 后续归属 |
| --- | --- | --- | --- | --- | --- |
| 1 | DeepSeek Chat | `crates/arbitrate-deepseek/tests/smoke_manual.rs`（`manual_deepseek_chat_and_stream_smoke`） | 未运行（未验证） | `deepseek_chat_smoke`（非空 choices 与正文长度） | 独立手工实测 / M6 终验前复核 |
| 2 | DeepSeek ChatStream | 同上 | 未运行（未验证） | `deepseek_stream_smoke`（非空流式正文、正常 `finish_reason`、无哨兵） | 独立手工实测 / M6 终验前复核 |
| 3 | DeepSeek Files | `crates/arbitrate-deepseek/tests/smoke_manual.rs`（`manual_deepseek_files_asr_tts_smoke`） | 未运行（未验证） | `deepseek_files_smoke`（上传 ID、`bytes > 0` 与页数） | 独立手工实测 / M2 资产链路前复核 |
| 4 | DeepSeek TTS | 同上 | 未运行（未验证） | `deepseek_tts_smoke`（合法 `RIFF/WAVE` 头部与 WAV 字节数） | 独立手工实测 / M5 语音前端前复核 |
| 5 | DeepSeek ASR | 同上 | 未运行（未验证） | `deepseek_asr_smoke`（正数 `duration_ms` 与非空转写） | 独立手工实测 / M5 语音前端前复核 |
| 6 | OpenCode 目录连通 | `crates/arbitrate-llm/tests/opencode_smoke_manual.rs`（`--release`） | 未运行（未验证） | `opencode_catalog_smoke`（`arbitrate/0.1.0` UA、目录模型数、非免费模型确认） | 独立手工实测 / M2 OpenCode lane 接线前复核 |
| 7 | OpenCode 聊天用量 | 同上（`--release`） | 未运行（未验证） | `opencode_chat_smoke`（正式 `/inference/go/openai/v1/chat/completions` 非空文本与正数 token 用量） | 独立手工实测 / M2 OpenCode lane 接线前复核 |
| 8 | OpenCode 网关计费资格 | 同上（`--release`）+ OpenCode 控制台账单核对 | 未运行（未验证） | 控制台计费来源确认 Go allowance 识别（若网关要求 `seek/` 前缀则按协议例外决策） | 独立手工实测 / M2–M6 决策门控 |

### 供 M2 消费的冻结接口清单

- `arbitrate-core::{types, pricing, budget}`：`Message`、`ChatResponse`、`Choice`、`ToolCall`、`ImagePart`、`FilePart`、`Usage`、`format_hit_ratio`；`pricing::{embedded_rate, set_model_rates, lookup_rate, pricing_for, OPENCODE_GO_MODELS, MODEL_V41_FLASH, MODEL_V4_PRO, MODEL_GLM_53, MODEL_OPENCODE_V41_FLASH}`；`budget::{embedded_limit, set_limits, known, limit}`。
- `arbitrate-deepseek`：`Client::{new, with_options, with_sleeper, chat, chat_stream, fim, upload_file, search, asr, tts}`、`StreamEvent`、`strip_reasoning_content`、`wire::*`、`vision::{ImageLoader, is_vision_model, resolve_images, without_images}`、`resolve::{FileResolver, resolve_files, without_files}`、`han::TTS_MAX_BILLABLE_CHARS`、`ApiError`、`Error`。
- `arbitrate-llm`：`Provider`、`ProviderFuture`、`ChatRequest`、`Message`、`ToolCall`、`ToolDef`、`Event`、`TurnDone`、`ProviderError`、`OpenAiProvider`、`CompatibleProvider`、`AnthropicProvider`、`GeminiProvider`、`transport::{TransportClient, Transport, DEFAULT_REQUEST_TIMEOUT, DEFAULT_CATALOG_TIMEOUT}`。
- `arbitrate-llm::opencatalog`：`Catalogue::{new, install, rows, snapshot, refresh}`、`CatalogClient::{with_options, fetch}`、`default_client`、`DEFAULT_MODELS_URL`、`parse`、`embedded`、`Model`、`Row`、`Snapshot::{fresh, usable, rows}`、`CatalogError`、`cache_path`、`load_cached`、`save_cached`、`enabled`、`enabled_from`。
