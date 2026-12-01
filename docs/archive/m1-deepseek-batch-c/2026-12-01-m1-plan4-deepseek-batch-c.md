# M1.1 DeepSeek 批 C 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** 为 DeepSeek 提供多模态消息编解码、Files API 上传和发送前附件解析。

**Architecture:** `wire.rs` 在同一个消息编码入口投影文本、图片和文件。上传使用现有 Client 和单层重试。发送方在历史副本上调用解析器，文件 ID 缓存由复用的 FileResolver 实例持有。

**Tech Stack:** Rust 1.90.0、workspace edition、Serde、reqwest 0.12.28 multipart、Tokio、共享回环 HTTP fixture。

## 全局约束

- 基线 `74b554c`，分支 `feat/m1-deepseek-batch-c`。阶段规格见本地父目录中的 `plans/m1-providers.md`，重点核对 vision、files、resolve 三项。在独立克隆中按本文执行，仓库内的跨批契约见 [Provider 契约](../../m1-provider-contract.md)。
- DeepSeek 的唯一工作区依赖为 core。沿用锁定的依赖和现有 multipart feature。cargo 构建、测试和 Clippy 使用 `--locked`。
- 新用例使用 Rust 合成数据、回环 HTTP 和注入替身。Go 提交 `cb27b90d2979f5f840526100b28ade586d034df9` 仅作静态参考。M1.4 另行登记线上资格。
- 领域类型沿用 `arbitrate_core::types`。资产库存储、提交时路由、会话持久化、agent 接线和计费记录归 M2。使用同一消息编码入口支持 Chat 与 ChatStream，两个客户端入口继续沿用批 A/B 的请求准备与重试契约。

- 按任务 1 → 2 → 3 验收。各任务先运行定向用例，记录预期失败和修复后的通过结果。工作区如已含实现草稿，缺少 RED 证据时在基于 `74b554c` 的隔离检出中逐任务应用已验收的前置改动与本任务的新测试，复验 RED 后回功能分支继续。已有草稿保留供核对，完成项以实际验证证据为准。
- 提交前先运行 `cargo fmt --all`，再运行 `cargo fmt --check --all` 和各任务的定向测试。每次只暂存该任务的变更。共享的 `lib.rs` 按任务提交该模块声明与重导出。

## 文件分工

| 任务 | 生产文件 | 验证文件 |
| --- | --- | --- |
| 1 | `crates/arbitrate-deepseek/src/{wire,stream,lib}.rs`、`crates/arbitrate-deepseek/src/vision.rs`（新增） | `crates/arbitrate-deepseek/tests/{wire,chat,stream}.rs`、`crates/arbitrate-deepseek/tests/vision.rs`（新增） |
| 2 | `crates/arbitrate-deepseek/src/files.rs`（新增）、`client.rs`、`lib.rs` | `crates/arbitrate-deepseek/tests/files.rs`（新增） |
| 3 | `crates/arbitrate-deepseek/src/resolve.rs`（新增）、`lib.rs` | `crates/arbitrate-deepseek/tests/resolve.rs`（新增） |

---

### 任务 1　共享 content 编解码与图片解析

**接口**：保留 `wire::encode_chat(&ChatRequest) -> Result<Vec<u8>, EncodeError>`、`wire::decode_chat(&[u8]) -> Result<ChatResponse, serde_json::Error>`。新增 `is_vision_model(model: &str) -> bool`、`type ImageLoader<'a> = dyn Fn(&str) -> Result<String, String> + 'a`、`resolve_images(messages: &[Message], load: Option<&ImageLoader<'_>>) -> Vec<Message>` 和 `without_images(messages: &[Message]) -> Vec<Message>`，从 crate 根重导出。

- [x] **写 codec 红测。** 保留现有纯文本原始字节断言，包括空正文省略、非有限浮点数拒绝。复用 `tests/support/provider_messages.rs::sample_turn()`，在克隆中给两个图片补 URL、文件补 ID、purpose 和 expiry。对首个消息断言完整 JSON 值，后续消息复用批 A 工具关联和 reasoning 断言，断言输入等于原克隆。再清正文检查数组直接从首张图片开始。分别传入 asset-only 图片与文件，断言相应错误。

```rust
assert_eq!(encoded["messages"][0], json!({
    "role": "user",
    "content": [
        {"type": "text", "text": "资料"},
        {"type": "image_url", "image_url": {"url":"https://fixture.invalid/one.png"}},
        {"type": "image_url", "image_url": {"url":"data:image/png;base64,AA=="}},
        {"type": "file", "file_id": "file-fixture"}
    ]
}));
```

- [x] **写双形响应与入口红测。** 通过 `decode_chat` 解码带 `choices[0].message.content` 的两份 Rust fixture。字符串 `"甲乙"` 和交错数组 `[{"type":"text","text":"甲"},{"type":"image_url","image_url":{"url":"https://fixture.invalid/image"}},{"type":"text","text":"乙"},{"type":"file","file_id":"file-fixture"},{"type":"future_part"}]` 均得正文 `"甲乙"`。数组得到 URL-only 图片、ID-only 文件，未知类型及缺 URL/ID 的 part 跳过。另测 null、缺省和空数组均得空正文，数字和对象 content 仍报解码错误。公开 Chat 测试捕获混合附件的 POST，返回带 parts 的 2xx 响应验证实际 decoder。公开 ChatStream 测试用混合附件贯穿既有四请求脚本，`503 → 200 空流 → 503 → 200 正常流`，断言四份原始 body 完全相同，附件顺序与 codec 预期一致。两个入口的 asset-only 用例都返回 `Error::Encode`，请求数为零。

- [x] **写图片解析红测。** 以同一个 user 消息混合 URL-only、可加载 asset、缺失 asset 和空 part。断言 URL-only 和空 part 原样直通，成功项保留 asset 并写 URL，失败项移除，正文按顺序追加 `\n\n[image: missing.png — 本地资产缺失: gone]`。用 panic 替身证明带 URL 的项跳过加载。缺 loader 时记录 `no image loader wired`，全部失败时 images 为空。调用 `without_images` 清空副本 images 并保留正文标记和 files。模型表测试只让 `deepseek-flash` 通过，覆盖旧 exp、其他模型、空值和含该 ID 的子串。

- [x] **执行红测。** 运行 `cargo test -p arbitrate-deepseek --locked --lib --test wire --test vision --test chat --test stream`。预期新接口缺失，或现有 codec 对附件报 `UnsupportedAttachments`。用最小 API 脚手架后重跑，分别确认 wire 的附件发送或接收用例和 vision 的解析用例因行为缺失而失败。

- [x] **实现。** 在 `wire.rs` 将 `OutboundMessage.content` 换成 `Option<OutboundContent<'a>>`，沿用原字段位置和 `Option::is_none` 省略规则。定义以下表达形式。用 `message.images` 和 `message.files` 原顺序构造 parts，有文本才压入 text。URL 或 ID 为空时返回 `EncodeError::MissingImageUrl { asset: String }` 或 `EncodeError::MissingFileId { asset: String }`，Display 给出对应 asset 与 `resolve_images` 或 `resolve_files` 的调用指引。替换旧的附件占位错误。序列化只读取可发送值。

```rust
#[derive(Serialize)]
#[serde(untagged)]
enum OutboundContent<'a> {
    Text(&'a str),
    Parts(Vec<OutboundPart<'a>>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OutboundPart<'a> {
    Text { text: &'a str },
    ImageUrl { image_url: OutboundImageUrl<'a> },
    File { file_id: &'a str },
}

#[derive(Serialize)]
struct OutboundImageUrl<'a> {
    url: &'a str,
}
```

  入站将 `InboundMessage.content` 定为 `Option<InboundContent>`，用 `#[serde(untagged)]` 的 `Text(String)` 或 `Parts(Vec<WireObject<InboundPart>>)`。先读取可缺省的 `type`，再按该类型解析对应字段。文本读 `text: Option<String>`，图片读 `image_url: Option<WireObject<InboundImageUrl>>`，文件读 `file_id: Option<String>`。拼接文本，生成 core 对应附件。未知类型直接跳过，即使其同名字段使用其他 JSON 类型。空标识跳过。保留其他 InboundMessage 字段映射。SSE delta 继续使用自己的文本增量类型，保持现有事件协议。

  在 `vision.rs` 用 `model == MODEL_V41_FLASH` 判定。克隆消息，逐条 `std::mem::take(&mut message.images)` 然后依原顺序重建。对 URL 非空或 asset 为空直接保留。其余调用 loader，成功且 URL 非空时设置 URL，缺 loader、加载失败或 loader 返回空 URL 时移除该项并追加标记。为返回空 URL 的 loader 增加测试，原因固定为 `image loader returned an empty URL`。空 part 按规格通过解析器，进入 encoder 时因缺 URL 被拒绝。清图函数只对克隆的图片向量调用 `clear()`。

- [x] **验证并提交。** 重跑上一条的单测及四个集成测试目标，预期全部通过且纯文本字节断言继续通过。格式化后提交 `feat(deepseek): 支持多模态消息双形编解码`。

### 任务 2　Files API multipart 上传

**接口**：从 crate 根重导出 `FileUploadRequest { filename: String, data: Vec<u8>, purpose: String }`、`FileObject { id: String, object: String, bytes: i64, created_at: i64, filename: String, purpose: String, page_count: i64, expires_at: i64 }` 以及 `FILE_MAX_BYTES: usize = 100 << 20`、`FILE_PURPOSE_USER_DATA`、`FILE_PURPOSE_TEXT_RECOGNITION`、`FILE_PURPOSE_RICH_LAYOUT_RECOGNITION`。公开入口 `Client::upload_file(&self, request: &FileUploadRequest, cancel: &mut watch::Receiver<bool>) -> Result<FileObject, Error>`，Rust 借用保证请求存在。

- [x] **写原始 multipart 与响应红测。** 参考 `tests/http_fixture.rs::records_multipart_order_headers_and_binary_payload` 从每个请求的 Content-Type 提取 boundary。按帧解析原始 body，先读 purpose，再读 file，末尾精确匹配结束标记。传 `a.pdf` 和 `[0, 255, 1]`，断言文件名和二进制内容。使用带 `/proxy` 的注入 base，确认 `POST /proxy/files` 和唯一的合成 Bearer 认证。脚本 `503 → 201` 下独立解析两份请求，允许 boundary 变化，要求两组 part 值、顺序、文件名及 part 内容类型一致。文件 part 的 Content-Type 为 `application/octet-stream`，purpose 的原始值为 `text_recognition`。响应取 `{"id":"file-fixture","object":"file","bytes":3,"created_at":1700000000,"filename":"a.pdf","purpose":"text_recognition","page_count":4,"expires_at":1700003600}`，逐字段断言映射。另测缺可选计数和日期时默认 0。

- [x] **写校验、错误和取消红测。** 空文件名、空数据、长度大于 100 MiB、空或集外 purpose 均返回 `Error::RequestConfig` 且零 HTTP 请求。恰好 100 MiB 通过本地校验，用已取消的 watch 确认到达重试入口且零请求。表驱动验证 `400` 直返 API 错误、`429 → 2xx`、断开传输后重试、无效 2xx JSON 后重试、连续可重试错误返回 `Error::Exhausted { attempts: 2, .. }`。使用通道控制 sleeper，断言 500 ms 参数、释放前仅收到一次请求、取消后得到 `Error::Cancelled` 且无重发。使用持续监听的 fixture，确保未预定请求也会被记录。

- [x] **执行红测。** 运行 `cargo test -p arbitrate-deepseek --locked --test files`。预期 upload API 未实现。若使用脚手架先让用例编译，确认回环请求和响应断言红测。

- [x] **实现。** 在 `files.rs` 定义请求、响应、常量和校验。允许的 purpose 字面值依次为 `user_data`、`text_recognition`、`rich_layout_recognition`。空 purpose 由此入口拒绝。读取响应时，先保存状态，再通过 `Response::bytes` 读完整 body。传输错误沿用 `without_url()`，非 2xx 用 `ApiError::from_body`，2xx 用 `serde_json::from_slice::<WireObject<FileObject>>` 并映射 `Error::Decode`。响应对象的缺省字段使用默认值（字符串为空、数值为 0）。显式 null 和类型错误按无效成功响应处理，由既有解码重试规则处理。在有副作用的上传上，服务端可能已处理前一次但客户端未收到有效结果；此处沿用已确定的单层重试预算，无法提供服务端恰好一次保证。上传成功返回服务端的 page_count 给 M2。

  在 `client.rs` 复用 Chat 的响应读取与状态分类，抽取 crate 内 `decode_success`，保留批 A 对截断响应的传输错误分类和先完整读取 body 的契约。新增 crate 内 `send_multipart_once(&self, endpoint: &str, form: reqwest::multipart::Form) -> Result<Response, Error>`。沿用 `Transport::request(Method::POST, endpoint)`、Bearer 认证、构建错误和执行错误分类。由 `RequestBuilder::multipart(form)` 设置 Content-Type，不经过 JSON 请求构建。对文件 part 调用 `mime_str("application/octet-stream")` 并把构建错误归 RequestConfig。通过现有 `self.retry` 包裹表单构造、HTTP 和响应解码，形成一次操作、两次尝试上限。

```rust
let form = reqwest::multipart::Form::new()
    .text("purpose", request.purpose.clone())
    .part(
        "file",
        reqwest::multipart::Part::bytes(request.data.clone())
            .file_name(request.filename.clone())
            .mime_str("application/octet-stream")
            .map_err(|error| Error::RequestConfig(error.to_string()))?,
    );
let response = self.send_multipart_once("/files", form).await?;
```

- [x] **验证并提交。** 运行 `cargo test -p arbitrate-deepseek --locked --test files --test http_fixture --test chat`。预期全部通过。用 `git diff --exit-code 74b554c -- Cargo.lock` 确认 lockfile 与基线相同，提交 `feat(deepseek): 支持 Files API multipart 上传`。

### 任务 3　文件 ID 缓存和发送前解析

**接口**：`pub mod resolve` 提供以下注入接口，crate 根重导出 `FileResolver`、`resolve_files`、`without_files`。解析返回消息副本。实际 Client 实现上传接口，测试注入替身；调用方持有注入依赖并按 lane 复用 resolver。

```rust
pub type FileLoader<'a> = dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync + 'a;
pub type FileClock<'a> = dyn Fn() -> i64 + Send + Sync + 'a;
pub type UploadFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<FileObject, Error>> + Send + 'a>>;

pub trait FileUploader: Send + Sync {
    fn upload<'a>(
        &'a self,
        request: &'a FileUploadRequest,
        cancel: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a>;
}
```

`FileResolver::new(load: Option<&'a FileLoader<'a>>, upload: Option<&'a dyn FileUploader>, now: Option<&'a FileClock<'a>>) -> FileResolver<'a>`。
`async fn resolve_files(messages: &[Message], resolver: Option<&FileResolver<'_>>, cancel: &mut watch::Receiver<bool>) -> Vec<Message>`。
`fn without_files(messages: &[Message]) -> Vec<Message>`。
时钟返回 Unix 秒。实现 `FileUploader for Client` 时，`upload` 返回 `Box::pin(self.upload_file(request, cancel))`。

- [x] **写缓存优先级和过期红测。** 用固定 `now=1000` 与记录上传参数的假 uploader。带 live id 的文件优先直通，即使同 asset 的缓存也存在，甚至 resolver 缺失。验证 expiry 0 和 1001 仍有效，expiry 1000 恰好到期。相同 asset 的空 purpose 与 `text_recognition` 共用缓存，`rich_layout_recognition` 发送另一份，随后推进时钟到缓存期限并重传。断言每次传 asset 原名、原始 bytes、正确 purpose；同条消息及跨消息重复 asset 使用同一 live cache 条目。成功回传 id 和 expiry，保留副本中的 asset，原始历史及其中的过期时间保持原值。

- [x] **写 fallback、集成和并发红测。** 表驱动检查无 resolver、缺 asset、缺 loader、缺 uploader、加载失败、上传返回错误、空或已过期的响应 ID、已取消上传。失败项逐个移除并追加 `\n\n[file: <asset> — 附件不可用: <reason>]`，asset 空用 `?`。断言成功项相对顺序、全部失败时 files 为空、`without_files` 保留图片与已有标记。使用暂停一次上传的 fake，确认其他 key 的解析继续运行，覆盖缓存锁释放和不同 purpose 的隔离。同一键并发冷 miss 使用暂停式 uploader 确认只发起一次成功上传，两方获得同一 ID。另测取消等待者可以立即返回降级副本并且不终止另一调用的上传。测试始终保留未取消调用的 watch sender。失败或发起方取消后，同一键仍可重新上传。另以回环实际 Client 实现 `FileUploader`，把 `sample_turn()` 的副本先解析图片和文件，再调用 `chat` 和 `chat_stream`，断言 upload 请求先发生、两个 chat 请求得到相同附件 ID、历史原样、没有额外上传。M2 agent 在需要时将批 B 的 `strip_reasoning_content` 用于相同发送副本。

- [x] **执行红测。** 运行 `cargo test -p arbitrate-deepseek --locked --test resolve`。预期 resolver API 缺失，用最小脚手架确认优先级、回退或集成断言失败。

- [x] **实现。** 使用 `Mutex<HashMap<(String, String), Arc<tokio::sync::OnceCell<FileRef>>>>`。私有 `FileRef` 保存 ID 和过期时间，purpose 取自归一化的键。元组避免 NUL 拼接歧义。默认时钟使用 `SystemTime` 和 `UNIX_EPOCH`。每次 resolve 取一次时钟快照，`expired(expires_at, now) = expires_at > 0 && now >= expires_at`。在 map 的短临界区选取或替换已过期的 slot，退出锁后调用 `get_or_try_init`。等待 slot 和实际尝试均可取消，沿用 `transport::until_cancelled`，向 uploader 传独立的 watch receiver 克隆。无效响应和失败不填充 slot。等待中的调用取得结果后也用自己的时钟快照判定过期。若结果已过期，重新获取 slot，只有 map 仍指向过期 slot 时才替换，避免覆盖另一调用已完成的刷新。用受控时钟和暂停上传重现跨过期边界的并发场景。分别记录同键合并与元组键相对于静态参考的实现差异。

  1. `file_id` 非空且有效时直通整个 part，保持原 purpose。
  2. resolver 存在且 asset 非空时，按 `(asset, normalized_purpose)` 获取未到期的条目并投影到副本。将空 purpose 归一为 `FILE_PURPOSE_TEXT_RECOGNITION`。
  3. 缺 resolver 返回原因 `no file resolver wired`，空 asset 返回 `file part has neither a live file_id nor an asset to re-upload`，缺依赖返回 `no Files API upload path on this lane`。调用 loader 取得完整 bytes，构造 `FileUploadRequest`，调用 uploader。上传失败将错误文本作为原因。空 ID 返回 `upload returned no file id`，已过期的返回 ID 记录 `upload returned an expired file id`。缓存成功响应的 id 和过期时间，投影到副本时填入用于上传的 purpose。保留原 asset。
  4. 对失败项执行 `message.content.push_str(&format!("\n\n[file: {name} — 附件不可用: {reason}]"))`，空 asset 把 name 设为 `?`。对成功项按原顺序收集。由 `Vec` 表示空文件集。`without_files` 克隆后清空 files。

- [x] **验证并提交。** 运行 `cargo test -p arbitrate-deepseek --locked --test resolve --test files --test wire --test vision --test chat --test stream`。预期全部通过。提交 `feat(deepseek): 解析发送前文件引用并缓存上传结果`。

## 批次验收

实现提交 `329e33a54f8440de0da2d4b0c5505dae0b22158d`。本机 macOS（`aarch64-apple-darwin`）使用 Rust 1.90.0，工作区测试 378 项通过、0 项失败、2 项既有生成器用例忽略。格式检查、工作区严格 Clippy、DeepSeek 全目标严格 Clippy、锁定构建和依赖图通过，`Cargo.lock` 与基线一致。

GitHub Actions 上该提交的 Linux、macOS、Windows 原生任务全部通过。Linux 任务通过 musl 和依赖审计，Windows 任务通过原生构建。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086/job/142488422648) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086/job/142488422242) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46602927086/job/142488422576)

- [x] 运行 `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`cargo build --workspace --locked` 和 `git diff --check`。核对全工作区测试中的依赖图结果，并运行 `git diff --exit-code 74b554c -- Cargo.lock`。对照三项任务的验收条件独立复核。
- [x] 推送实现分支，记录同一实现 SHA 的 Linux、macOS、Windows 原生 CI 以及 Linux musl 和依赖审计。三平台通过后更新 `docs/m1-provider-contract.md`，保存验收快照至 `docs/archive/m1-deepseek-batch-c/2026-12-01-m1-plan4-deepseek-batch-c.md`，记录本机平台、用例计数、已签收的实现 SHA 和 CI 链接，再提交和推送文档。
- [ ] 创建以 main 为目标的 PR。等待 PR CI 与评审，再按仓库规则用 merge commit 保留验收 SHA。合并后 fast-forward 本地 main，验证历史包含实现提交，再删除本地功能分支。
