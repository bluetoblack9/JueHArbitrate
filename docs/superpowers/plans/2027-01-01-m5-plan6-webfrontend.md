# M5 Plan 6　WebFrontend 与冻结页面接入

**目标**　交付可由 Plan 5 控制面驱动的 Web 前端。浏览器通过 HTTP 发送消息和查询资产，通过 SSE 接收逐轮回复、用量和后台任务变化。Plan 7 只需在启动前注册方法、挂载语音并装配 `arbitrate serve`。

## 1. 范围与基线

- 依据[迁移表 §3.4](../../MIGRATION.md#34-m5)、[总纲](../../seek-rust-rewrite-plan.md#重写与评审边界)、[M5 §1、D2、§3.1、§7](../../plans/m5-surfaces.md)、[D18、D19](../../DECISIONS.md)、[存储 §13](../../m2-state-schema.md)和[CLI 审计 J13](../../cli-source-audit.md)。Rust 基线 `main @ 417ec49544ed683f8c4e90e260d61bcdaab5169f`，Plan 2 RPC 和 Plan 5 控制面均已合入。
- 每台设备按 `UPSTREAM-REFERENCE.local.txt` 优先、[仓库记录](../../../UPSTREAM-REFERENCE.txt)兜底，核实本地 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 及所需文件可读，缺失即停止并请开发者补齐。下文上游文件相对该提交，Web 源码及同名测试均在 `internal/controlplane/`。从 `docs/prd/feature-web-frontend.md` §2、3、5、8 读设计，以锁定源码和测试核实线上行为，已确认的 Rust 契约优先。
- 仅用 Rust 实现和验收。无 Go 源码、工具链、产物、脚本转调、上游运行或输出对照。使用 Rust 自有 `~/.arbitrate`、项目 `.arbitrate`、显式 `SEEK_HOME` 等覆盖，不探测、转换或兼容旧目录、配置、记录。保留 `X-Seek-*`、`seek_web_token`、`web:default` 及冻结页面原文。产品命令统一为 `arbitrate`。
- 生产代码在 [controlplane](../../../crates/arbitrate-surfaces/src/controlplane/mod.rs) 增加 `web`、`web_auth`、`web_static`、`web_stream`、`web_rpc`、`web_subagents`、`web_topic`，内部模块保持私有。导出 `WebConfig`、`WebFrontend`、默认地址及必要装配接口。仅 T4 涉及既有前端端口与 Router。复用 [surfaces 清单](../../../crates/arbitrate-surfaces/Cargo.toml)和[工作区](../../../Cargo.toml)已启用的 Hyper 1 HTTP/1 服务端、Tokio、http-body-util、flate2 Rust 后端、sha2、base64、subtle。核对[依赖图](../../../tests/dependency_graph.rs)，不引入新依赖、Node 构建、UI 反向依赖或 core 网络能力。
- 并行边界　Plan 7 可独立做 Speaker 与 feishu，待本计划合入后在同一 Web 实例上配置 Voice、方法集、服务参数与调度。双方合入时复核 `controlplane/mod.rs` 导出和端口调用。这里不改 CLI 分发、部署、前端资产、Plan 7 的 ASR/TTS 或 Plan 8 的五入口验收。

## 2. 实施任务

各任务先用 §3 的失败场景确认缺口，再实现，对照正反路径复核。T1–T3 建立公共 HTTP 链路，T4 与 T5 分别接入流和 RPC，T6 复用 T4，T7 联调后交付。

### T1　配置、密钥与服务生命周期

- [x] 对照 `webfrontend.go` 的 `NewWeb/checkWebAddr/ensureToken/Run`。构造即提供空 [Registry](../../../crates/arbitrate-surfaces/src/rpc/registry.rs)。默认地址 `127.0.0.1:8790`，仅允许 localhost（忽略大小写）、127/8、::1、100.64.0.0/10，IPv4 映射地址按 IPv4 分类。空配置才用默认值，拒绝空主机、通配、LAN、公网和其他域名，绝不靠 DNS 把普通域名变成合法地址。范围错误优先于文件操作，诊断含原地址及许可网段。配置错误保留到 `run` 报告。端口是否合法及占用由监听阶段判断；能解析出主机时先核范围，未能拆分的地址不得绕过范围检查成功监听。
- [x] 允许注入地址、token 和 bindings 路径、项目数据根及横幅接收端。默认从 [Paths](../../../crates/arbitrate-core/src/paths.rs) 取 `serve_web_token()`、`serve_bindings()`。同实例一次初始化并记住成功或失败。按 §13 仅缺失时创建，复用 [atomic](../../../crates/arbitrate-state/src/atomic.rs) 的 `ensure_dir_0700` 和三次 `random_bytes_8`，24 字节转 48 位小写 hex，无 JSON 包装。新目录 Unix 0700、文件 0600，同目录私有临时文件写完同步后以不覆盖方式原子发布，并发首启遇已有文件则读回胜者，清理本次临时文件。现有文件 trim 后至少 16 字符，短值、非普通文件、读取或生成失败显式报错，保留原件。此处按 Rust Schema 收紧上游的静默重新生成。
- [x] 落实 [Frontend](../../../crates/arbitrate-surfaces/src/controlplane/frontend.rs) 的 `name() = "web"`、`run(CancelSignal, mpsc::Sender<Inbound>)`、`send`、`stream_sender`。Tokio 监听，`TokioIo` + Hyper HTTP/1 每连接独立处理。监听成功才发布入口及一次 `web: up: http://<addr>/?token=<tok>` 横幅，默认 stderr。测试用回环端口 0，通过就绪信号取实际地址。除指定横幅、换票外，不在响应、日志或诊断泄漏密钥。
- [x] 由运行期管理监听、连接和订阅任务。停机停止接收，取消并回收含长连接和阻塞入队的任务，释放入口发送端，不能等 SSE 自然结束。正常取消返回成功，服务故障交给 [serve](../../../crates/arbitrate-surfaces/src/controlplane/serve.rs)；由它负责已入队消息的排空与 `exit_code`。磁盘操作移至阻塞线程，跨等待不持共享同步锁。

### T2　公共防护与静态页面

- [x] 按 `webfrontend_auth.go` 和 `webfrontend.go:handler` 固定顺序。所有路径先按 Host 去端口检查同一许可范围，拒绝时直接 403 JSON，覆盖换票、错误路径和语音。再统一附加 CSP、协商 gzip、路由。按 HTTP 语义处理 IPv6 括号和端口，不信任代理转发头。查询参数百分号解码、同名取首值，Cookie 按名称精确读取。
- [x] 非空 `token` 查询值 → 精确 `Authorization: Bearer <tok>` → `seek_web_token` Cookie。空查询继续查找，选中的非空凭据错误不能降级，用 `subtle` 恒时比较。受保护路由无效返回 401。仅 Cookie 鉴权的 `/msg` 与已挂载 `/voice` 需要写闸，优先比较非空 `X-Seek-Token`，否则要求 Origin 与实际 scheme、Host（含端口）整串忽略大小写相等，失败 403。写闸头本身不能充当登录凭据。以上先于方法检查和读体。
- [x] 根路径仅有效的非空查询 token 触发 303，Location 为裸 `/`，设置 `seek_web_token`、Path=/、HttpOnly、SameSite=Lax，仅 TLS 加 Secure。无效或缺失时匿名返回 200 `text/html; charset=utf-8`，无换票。未知路径 404。使用 `include_bytes!` 嵌入[冻结 HTML](../../../assets/webfrontend.html)，保留 LICENSE、NOTICE 原始字节。
- [x] 按 `webfrontend_static.go` 从实际内联 script/style 标签之间的原字节逐块计算标准 Base64 的 SHA-256，缓存 `default-src 'self'` 和各自的 `script-src`、`style-src` 自身来源与哈希列表。不得放宽到 unsafe-inline/eval。按逗号分项、忽略分号参数和大小写匹配 gzip，保持锁定版行为。非 HEAD、无已有编码、类型为 HTML/CSS/纯文本/JavaScript/JSON 才压缩，设置 Content-Encoding，移除未压缩长度，协商分支保留已有 Vary 或补 Accept-Encoding。成功的 SSE 流永远不压缩、不聚合。

### T3　会话选址、消息与状态

- [x] 对照 `webfrontend_conv.go`。先取非空 `X-Seek-Conversation`，再取 `conv`，都空才用 `default`。限定 1–64 字节 ASCII 字母数字及 `._-`，非法返回 400，诊断限长，不能退到默认会话。通过 `ConvID::new("web", native)` 生成键。此规则供 /msg、/state、/events、/subagents 与语音复用，/rpc 不依赖绑定。
- [x] `POST /msg` 写闸后非 POST 405，解析 conv 后最多读取前 64 KiB 解码首个 JSON 值，要求 `text` 非空且非全空白，截断不能解码、坏体和空值 400。保留原文字节及指令，构造 `Inbound`，sender 为 web、direct_at 为 true、event_id 为空。未启动或入口关闭返回 503；队列满时等待容量或取消。按上游请求上下文的取消语义，入队等待属于请求本身，连接层检测到断开并取消请求或服务停机时，释放未完成的等待，不能另起脱离请求的投递任务。已入队消息不回撤。入队才回 202 `{"ok":true}`。
- [x] `GET /state` 每次按 conv 从 [BindingStore](../../../crates/arbitrate-surfaces/src/controlplane/bindings.rs) 读取与 Router 同一路径，返回 `{bound,project,session}`。仅 NotFound 映射 false 和两个空串，损坏或 I/O 失败 500，不修复、不落盘。HTTP 错误统一 JSON `{error}`，未知路径保持 404。根页面、状态与事件按锁定处理器提供 GET，不对这三者额外添加源码没有的 POST-only 或 GET-only 闸。

### T4　SSE、逐轮回复与计费

- [x] `GET /events` 完成鉴权、conv 和 T6 的可选 topic 校验后才返回 SSE。先完成订阅注册再让客户端看到首帧，避免页面先订阅后取快照期间漏推。头为 `text/event-stream`、`Cache-Control: no-cache`、`X-Accel-Buffering: no`，首帧 `retry: 3000\n\n`，每 15 秒 `: ping\n\n`。用 `hyper::body::Body` 逐帧产出 Bytes，命名事件先写 `event: <name>\n`，再写 `data: <单行 JSON>\n\n`，默认回复无 event 行。断连、写失败、关闭和 body 被丢弃均注销。
- [x] 每 conv 多标签扇出，每订阅独立 16 帧，满则丢该订阅的新帧，零订阅不缓存。末订阅移除 conv 的订阅项，不删除仍在执行的 run。慢客户端不能阻塞其他订阅或 [Executor](../../../crates/arbitrate-surfaces/src/controlplane/executor.rs)。
- [x] 按 `webfrontend_stream.go` 实现 `StreamSender::send_stream`，`Frontend::stream_sender()` 返回共享同一扇出状态的发送端。首个 RunEvent 即生成 run，16 字节 OS 随机数转 32 位 hex，随机失败沿用 `run-0`，不得用 event_id。按 `kind` 处理，agent_start 记 model，agent_end 记 session_id，两者不发帧。非 reasoning 的 text_delta 发 `delta{run,text}`；tool_start/end 发 `tool{run,id,name,phase,ok?}`，phase 为 start/end，仅成功结束带 `ok:true`。不泄漏推理、参数、结果、错误正文或其他内部事件。
- [x] turn_end 逐轮发 `usage{run,prompt,completion,cache_hit,cost_usd}`。使用 [pricing](../../../crates/arbitrate-core/src/pricing.rs) 的 `cost(model,current_tier(now_unix),&Usage)`，miss 为 prompt 减 hit 后下限 0，保留 hit。终答 `send` 取走且只取走对应的 run，发默认 `{conv,text,run?,session_id?}`，conv 含 web 前缀，空 sid 省略。无流时仅 conv 和 text。
- [x] 核对 [Router](../../../crates/arbitrate-surfaces/src/controlplane/router.rs) 的 `handle_prompt → run_stream_with → reply`。执行器在终答前释放会话锁，仅用全局 conv 查找最新 run 会误收下一轮。为 `Frontend` 提供默认无覆盖的可选每次请求发送端，如 `for_run() -> Option<Arc<dyn Frontend>>`。Router 对每个普通请求只取一次，事件和成功、失败、取消终答都用同一个发送端。Web 共享订阅表，按请求隔离 run 元数据；普通指令和语音回复不消费在途 run。保留原有前端默认路径、取消排队与执行中请求、文本先发再播报。单个已出帧的流中 /cancel 的确认和被中断终答共两条，恰一条关闭对应气泡，不靠文案猜测归属。保留锁定 `router.go:handlePrompt` 与 Plan 5 的绑定读取顺序。重叠请求在执行器排队前已取会话快照，只保证同 conv 子进程串行及各自的流归属。

### T5　只读资产 RPC

- [x] 启动前通过 `WebFrontend::rpc_registry_mut(&mut self)` 取得可变注册表，运行期共享只读表。与 T7 使用同一装配阶段检查，已启动时获取可变注册表须返回错误。裸 Web 不注册方法；本计划用 [register_all_with](../../../crates/arbitrate-surfaces/src/rpc/methods/mod.rs) 注入测试 Paths 和 Store，先实际创建临时 sessions 目录（显式注入时 Plan 2 会探测目录）。Plan 7 在实际装配时调用 `register_all`。与 Stdio 三方法保持分离。
- [x] `POST /rpc` 只做读鉴权，非 POST 405。按实际收到的字节有界读取至 1 MiB + 1，读失败 400，超限 413。无需 Cookie 写闸、conv 或 Content-Type 前置检查。原始请求体交给 [dispatch_asset](../../../crates/arbitrate-surfaces/src/rpc/asset.rs)，保留 Plan 2 的 id 回显和错误。合法通知不调用方法，返回空 204；显式 `id:null` 仍是调用。其余信封、方法和业务结果均以 HTTP 200 JSON 返回，不手写第二套解析器。
- [x] 按 [Plan 2 实际测试](../../../crates/arbitrate-surfaces/tests/rpc_assets.rs)构造会话、记忆、项目和 hooks 数据，逐项检查 [M5 §3.1 D](../../plans/m5-surfaces.md) 的 7 项页面方法与 5 项补充方法的真实响应。覆盖会话分页、空集合、记忆、统计、项目和 hooks，查询前后比对 Rust 数据目录，无写入、无旧数据回退。

### T6　子代理面板与项目订阅

- [x] `GET /subagents` 先鉴权，再检查方法（405）、conv 和绑定。未绑定 400 并提示 /bind，读取错误 500。构造 [SubagentStore](../../../crates/arbitrate-state/src/subagents.rs) 时使用注入的 Paths 和绑定项目。以 `list_project(&ListFilter)` 的 subagents 返回数组，空索引 `[]`，非空 parent 筛选。非空 sub 优先，忽略 parent 从整个项目查找，未知 404。用命中行的 parent_sid 和 sub_sid 调 `last_assistant`，返回 `{sub,last_assistant}`，None 为空串，真实错误 500。不能用请求值拼路径。
- [x] 列表、详情与推送共用传输 DTO，对照 `internal/subagent/types.go`。保留 sub_sid、parent_sid、parent_turn、description、status，agent_type 改键 type；started_at 与可选 ended_at 从 Unix 秒转 UTC RFC3339。按上游零值规则省略空 worktree_path、resumed_from、background、notified、reason 及全零 tokens；tokens 出现时 prompt、completion、cache_hit 三项均在，状态覆盖 active/completed/failed/killed/orphaned/promoted。不直接序列化磁盘行或暴露内部诊断。
- [x] 空 topic 仅订阅聊天，无绑定要求。非空只接受 subagents，非法或未绑定在写流头前回 400 JSON，读取绑定失败等可报告的前置错误回 500。`index_path()` 仅返回路径，`Follower::new` 和 `poll` 按现有容错语义运行，缺索引仍可订阅，不要求先打开文件。按订阅当时的 `index_path()` 共享单个 `Follower::new` 及轮询任务。启动时预折叠已有记录，不回放，间隔 1 秒 `poll()`，用 FollowPush 的 event 和 subagent 发 `event: subagents` 与 `{topic:"subagents",event,sub}`，半行留待补全，跳过坏行，notified 只更新折叠状态，不另发帧。
- [x] 同连接同时收本 conv 聊天和本项目 topic。每订阅的 topic 队列独立，256 帧满时淘汰最旧帧，慢订阅不影响其他客户端。首订阅并发建立时避免重复任务，注销用订阅 ID，最后一个退出时移除并停止任务，旧任务不得向重建后的组发送。切换项目后新 GET 与重连流按新绑定取数，既有流不跨项目迁移。

### T7　挂载接口与联调

- [x] 对照 `voicefrontend.go:Attach/handleUpload/Send`、`internal/servecli/servecli.go`。由 `WebFrontend::mount_voice(&mut self, handler)` 提供启动前一次挂载接口，重复挂载显式拒绝且保留原处理器。运行配置只在启动前可变，首次 `run` 后不再允许注册或挂载（包括退出后重新取得可变引用的情况）。未挂载 /voice 为 404。已挂载时 Web 负责外层 Host、CSP、压缩、认证、Cookie 写闸和 POST 校验。向处理器传原始 `http::Request<hyper::body::Incoming>`，使用返回 boxed Send future 的异步接口，响应状态及 JSON 或错误经同一 Web 响应层返回，共用会话解析器，保留先检查设备与事件头再解析 conv 的顺序。Plan 7 负责标识校验、8 MiB 音频边界、格式、队列、ASR 与设备映射。
- [ ] 通过 `WebFrontend::push_handle()` 暴露只持有扇出状态的 Web 推送句柄，不反向持有前端。语音替身按目标 Web conv 发 `voice{text}`、`voice-error{error}` 和默认 `{conv,text}`，不结束文字 run。接入真实 `serve`、Router、Executor、BindingStore 和 Rust 子进程替身，验证全链路及关停。提交前核对最新 main 的 Plan 7 并行差异，按[代码评审](../../workflows/code-review.md)记录实现、关联影响和本地结果，按[仓库流程](../../../AGENTS.md)完成 CI、覆盖记录、归档与 PR。

## 3. 行为覆盖与验收矩阵

下列为待实施用例，集成测试放在 `crates/arbitrate-surfaces/tests/`，私有逻辑在同模块单测。只用合成 Rust 数据、临时目录与本机回环，HTTP 测试可用 Tokio TCP 读写真实 HTTP/1 帧（正确处理分块、压缩和持续流）。不用浏览器、真实凭据、外部网络或上游二进制作为自动化依赖。用可控时钟、通道屏障及有限超时替代固定睡眠。验收时在本节后补实际 Rust 用例、结果与偏差归属。

| 本地上游锚点 | 任务与 Rust 目标 | 应观察的结果 |
| --- | --- | --- |
| `webfrontend_test.go` 的 DefaultAddrPinned、AddrScope、Run*，`internal/servecli` 的 BadWebAddrFails | T1，`controlplane_web` | 默认值与端口 0，IPv6 loopback，CGNAT 两端与相邻地址，拒绝全接口、LAN、域名且不创建文件。区分语法错误和监听失败。首次创建、重启复用、并发创建、已有短值及读取失败不覆写，Unix 权限；横幅、实际访问、取消含长流的服务、只启 Web 失败映射 2。 |
| `webfrontend_auth_test.go` 全组、`webfrontend_static_test.go`、`webfrontend_test.go` 的 Root* 与 Page* | T2，`controlplane_web` | 逐路由 Host 拦截优先，空查询穿透、错误高优先凭证、Cookie 写闸正反与冲突头、换票属性。HTML 字节及 [SHA 固定值](../../../tests/assets.rs)、无外链和危险 HTML 插入、CSP 双向比对，gzip 解压 HTML/JSON、HEAD 与 SSE 旁路。 |
| `webfrontend_test.go` 的 Msg*、State*、SSE*、SendWithoutSubscriberDrops，`webfrontend_conv_test.go` | T3–T4，`controlplane_web`、`controlplane_web_stream` | 64 KiB 前缀内完整值和跨界截断、空白与坏 JSON、未就绪、单个完整 HTTP/1 请求在队列满时用屏障确认正在等待，关闭真实客户端并确认请求已取消，再腾空队列，断言无迟到消息；重复消息各入队，默认及指定会话重启可读、坏绑定不改写；非法或冲突会话头、多标签、跨会话、断开重连、首帧心跳、16 帧满丢新及慢读者。 |
| `webfrontend_cmd_test.go`、`webfrontend_stream_test.go`、`webfrontend_usagebar_test.go` | T3–T4、T7，`controlplane_web_stream` 与 `controlplane_router` 的真实路由联调 | 未绑提示、缺参 /bind、绑定后普通消息，收到终答并核实会话写回后再发下一条，从子进程 argv 验证 `-resume <sid>`，从 SSE 验证新 run。另查 /projects 当前标记、/new 清 sid、/switch 换项目、空闲与在途 /cancel。逐帧解码校验同 run、成功和失败工具、隐藏字段、多 turn 用量及权威终答；固定时刻核峰谷、GLM、未知模型和 hit 大于 prompt。在执行器释放会话锁后、首轮 `send` 取出 run 前设置测试屏障，待次轮已出帧再放行首轮，核对两个 run 和各自终答。另验取消不遗留 run、不同 conv 可并行。 |
| `webfrontend_rpc_test.go`、`webfrontend_rpc_friction_test.go`、`internal/servecli/servecli_webmethods_test.go` | T5，`controlplane_web_rpc` | 空表 -32601；单调用、批量 -32600、坏 JSON -32700、坏参数 -32602、测试方法返回 -32603、业务错误带 data、字符串及数字 id 原样回显、显式 null id 和 `result:null` 保留、通知零调用、Cookie 只读、恰好 1 MiB 和分块超限。HTTP 覆盖 session/list、session/get、session/messages、memory/projects、memory/list、memory/get、stats/cache、project/list、project/get、hooks/list、hooks/audit/tail、stats/friction。核实 friction 的重复、拒绝与未知会话 -32001 和 data.sid。实际启动注册由 Plan 7 复验。 |
| `webfrontend_subagents_test.go`、`internal/subagent/transcript_test.go`、`webfrontend_topic_test.go` | T6，`controlplane_web_panel` | 鉴权、方法、未绑、空项目、过滤、详情优先、缺记录与 transcript、各状态和时间/用量字段。错误仍为 JSON；历史不重推，缺索引时建立订阅再首次写入、首轮轮询前追加不丢，notified 后 GET 可见且无额外帧，同项目只建一个任务，异项目双向隔离，普通流无 topic，257 帧保留末 256，退订、重订和关停无残留。 |
| `webfrontend_panel_e2e_test.go` 的 PanelE2EBackgroundSpawn、PageTaskPanel | T6–T7，`controlplane_web_panel` | 按[后台子代理测试](../../../crates/arbitrate-agent/tests/subagent.rs)用 SessionBuilder 和脚本化 Provider 驱动真实后台任务，先订阅再取空列表，等待 started 后放行子任务，收到 completed，GET 与 SSE 折叠一致，详情取已提交的末条 assistant。核冻结页面第二条 EventSource、切换项目重订和详情刷新。 |
| `voicefrontend_test.go` 与 `webfrontend.html` 的录音及监听逻辑 | T7，`controlplane_web`、`controlplane_web_stream` | 未挂载、重复挂载、坏 Host、无凭据、Cookie 缺同源、合法 POST，替身核原始上传头和字节。两个标签、另一 conv、在途文字流交错，语音三种推送只到目标且文字仍能正确收口。 |

`internal/servecli/websmoke_test.go` 的产品入口冒烟由 Plan 7 承接。此处真实路由联调用现有 [controlplane_router](../../../crates/arbitrate-surfaces/tests/controlplane_router.rs) 的无默认 harness 测试目标，在其子模块登记独立用例，复用 [cp_stub](../../../crates/arbitrate-surfaces/tests/cp_stub/mod.rs) 的自启动和独立线程栈；先用现有 `happy` 与 `stream_batches`（含坏行、工具、推理及用量），仅补缺少的可控挂起与多 turn 场景，保留旧模式、命令过滤和退出语义。测试必须核对注册并实际执行。普通 libtest 二进制不可当作接受 `-p` 的产品替身。

## 4. 本地验收范围

本计划是 M5 中间计划。开发时按任务定向运行，先核对拟新增测试目标已建立。最终因调整共享前端端口、Router 和子进程测试替身，按[计划评审 §4](../../workflows/plan-review.md#执行计划的本地验收范围)升级为全工作区回归。覆盖 surfaces 全部模块（含原有控制面、RPC、ACP）、core 路径及计价、state 子代理与会话、agent 后台任务、根 CLI 与资产和依赖图。Plan 8 仍在汇合版本执行阶段收口。

```sh
cargo test --locked -p arbitrate-surfaces --lib web -- -q
cargo test --locked -p arbitrate-surfaces --test controlplane_web --test controlplane_web_stream --test controlplane_web_rpc --test controlplane_web_panel -- -q
cargo test --locked -p arbitrate-surfaces --test controlplane_router --test controlplane_serve --test controlplane_executor --test rpc_assets -- -q
```

最终基线统一运行以下门禁。上面的定向测试已由最终全量命令覆盖，输入未变且有完整证据时不重复运行。默认 feature，无新增平台依赖或特性，feishu 专项在 Plan 7。按[代码评审 §7](../../workflows/code-review.md)监控超时和复测；代码变更仍需 Linux、macOS、Windows 原生 CI 全部通过。真实服务命令与语音链路在 Plan 7，浏览器手测在 Plan 8，在线实测按 M6。当前计划评审只静态核对。

```sh
cargo fmt --check --all
cargo check --workspace --locked
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
git diff --check
```

## Review Status

- 状态　已通过（已冻结）。按下列正文规则计算的冻结 SHA-256 为 `9a6236997a207b399632390ccd7675ea6cd1efd00771daa151b53030c6d2dde9`。
- 正式完整评审 2/3，按[计划评审 V1.4](../../workflows/plan-review.md)执行。正文从文件开头至本标题之前，含空行、UTF-8、LF，任务行复选框还原为未选。正式通过版 SHA-256 为 `b851f60b22b72e0d60db69c27e1c1022fa938355f0f286b644e210f692921ed2`。
- 基线与覆盖　§1 的 Rust `417ec49` 与本机 Seek `cb27b90`、M5 D2 和 §3.1、存储 §13。§3 映射 T1–T7 与上游测试。M5 中间计划，§4 因公共端口和测试替身升级到工作区回归。
- 首评修正　P6-01 在 T3、§3 补齐满队列时客户端断开后的取消验证。P6-02 在 T5、T7 和 §3 明确启动前注册及语音装配边界，补齐显式会话目录、通知、空结果及错误信封测试。第二轮反查 HTTP、事件、注册表、路由及用例，修正已静态核实。
- 独立全量复评 2/3，起点为正式通过版 `b851f60b…`。两位未参与首评的评审者先按本地锁定源码、冻结页面、Rust 接口及测试独立核对，再交叉复核首评记录与修订内容。
- 复评修正　P6-03 在 T3、§3 以连接层已观察到取消为准，加上等待入队与确认取消两个同步点。P6-04 在 T4、§3 区分会话写回后的续作与排队请求的流归属，在执行器释放会话锁与发送终答之间验证交错。P6-05 在 T6、§3 区分绑定读取失败与 Follower 容错，明确空索引可订阅、notified 不推送。已逐项静态复核。
- 正式与独立评审均已覆盖全部适用维度并完成第二轮复核。未解决 P0/P1、延后 P2 均无。具备开工条件，待授权实施。本次仅静态评审，未构建或运行测试。

## 5. 实施与行为覆盖记录

2027-01-01，分支 `feat/m5-plan6-webfrontend`。以 §1 的 Rust 和本地 Seek 基线实施。远端 `main` 本次核对仍为 `417ec49`，提交前若有变化需复核 Plan 7 的装配接口。冻结页面及许可文件、依赖、构建配置、产品 CLI 均未修改。

| §3 上游锚点 | Rust 实测入口与证据 |
| --- | --- |
| 地址、token 与服务退出 | [web_auth](../../../crates/arbitrate-surfaces/src/controlplane/web_auth.rs) 的范围、并发首启、已有文件与权限用例。[controlplane_web](../../../crates/arbitrate-surfaces/tests/controlplane_web.rs) 的 `scope_token_lifecycle_restart_and_errors`、`startup_distinguishes_scope_syntax_and_occupied_ports` 覆盖端口 0、实际访问、长连接停机和单前端故障退出码 2。 |
| Auth、Static、Root、Page | [web_static](../../../crates/arbitrate-surfaces/src/controlplane/web_static.rs) 固定内联哈希、检查危险插入与外链、解压页面和 JSON。`exchange_host_gates_and_frozen_page`、`write_gate_before_method_conv_and_payload` 通过真实 HTTP 检查 Host、凭据优先级、换票、同源写闸和方法顺序。 |
| Msg、State、Conv、SSE | `blocked_admission_ends_with_the_request_or_the_listener` 用满队列及持有发送端的许可等待作屏障，确认断开和停机释放请求，已入队项保留。`state_survives_restart_and_bad_bindings_are_never_repaired` 核实重启与损坏路径。[controlplane_web_stream](../../../crates/arbitrate-surfaces/tests/controlplane_web_stream.rs) 与 [web_stream](../../../crates/arbitrate-surfaces/src/controlplane/web_stream.rs) 覆盖重连、15 秒心跳、独立 16 帧队列及清理。 |
| Cmd、Stream、UsageBar | [controlplane_router 的 Web 子模块](../../../crates/arbitrate-surfaces/tests/controlplane_router/web.rs) 的 `web_router_*` 四例串接真实 serve、Router、Executor 和 Rust 自启动替身。检查 `-resume`、工具与用量、同会话终答交错、跨会话并行和取消后的新请求。`usage_cards_at_fixed_shanghai_peak_and_off_peak` 核峰谷、GLM、未知模型及 cache hit 越界。 |
| RPC、Friction、WebMethods | [controlplane_web_rpc](../../../crates/arbitrate-surfaces/tests/controlplane_web_rpc.rs) 的两例经回环 HTTP 验证通知、空值、错误信封、分块及 1 MiB 边界，逐一调用 12 个真实只读方法，比较查询前后的文件树与内容。 |
| Subagents、Transcript、Topic | [controlplane_web_panel](../../../crates/arbitrate-surfaces/tests/controlplane_web_panel.rs) 核对六种状态、详情、转录失败、跨项目隔离与重订。[web_topic](../../../crates/arbitrate-surfaces/src/controlplane/web_topic.rs) 验证首订阅预折叠、坏行与半行、共享轮询、257 帧溢出及退订回收。 |
| PanelE2E、PageTaskPanel | `background_agent_updates_the_panel_and_commits_the_detail_transcript` 由脚本化 Provider 驱动真实后台任务，比较 SSE、列表和末条已提交回复。静态检查冻结页面的第二条 EventSource、项目切换与详情刷新。 |
| Voice 接口 | `mounted_voice_shares_protection_and_preserves_upload`、`fanout_voice_and_overlapping_runs_do_not_steal_the_closeout` 验证挂载时机、原始上传、三类推送及文字 run 收口。实际语音和 CLI 装配由 Plan 7 验收，浏览器手测由 Plan 8 承接。 |

开发中修正了消息字段大小写及重复字段的解析顺序。面板夹具改用合法会话 ID、真实事件序列化及独立的 orphaned 与 completed → promoted 状态路径，保留原有存储约束与等待上限。

### 本地验证

- macOS arm64，Rust 1.90.0。相对 `417ec49` 的 18 个变更及新增 Rust 文件按路径排序，每项拼接路径、NUL、文件 SHA-256 小写十六进制和 LF，整体 SHA-256 为 `7457cd8348b2de9883b0ba8f48212827fc4bf9e9d9af8dfb8301548b33dde52b`。不含本计划记录。
- §4 的格式、工作区 check、严格 Clippy、工作区测试与差异空白检查通过。Cargo 使用 `--config build.incremental=false --target-dir target/m5p2-check.n1pHsC8N`，全量测试另加 `--no-fail-fast`，默认 feature，退出码 0。223 个测试二进制和 9 组文档测试。标准汇总 2313 通过、0 失败、9 忽略。静默模式下无计数的 cron_process、controlplane_executor、controlplane_router 和 sandbox_trampoline 均成功退出，未计入 2313。
- Web 模块单测 17 项，HTTP、面板、RPC、事件流各 8、6、2、4 项。另用 `cargo test --locked -p arbitrate-surfaces --test controlplane_router -- web_router` 核实 4 项联调均执行并通过。新增用例共 41 项，计数与全量回归有重叠。
- 额外执行 surfaces 的 `--all-targets` 严格 Clippy 时，原有 `tests/acp_headless.rs:83` 触发 `clippy::type_complexity`。该文件不在本次修改范围，保持原样。单独对 surfaces 库及本次涉及的五个集成测试目标执行严格 Clippy 通过。
- T7 的挂载与本地联调已完成。最后一项仍包含后续交付，暂不勾选。以上为开发验证，正式代码评审、独立复评、三平台原生 CI、归档与 PR 尚未执行。
