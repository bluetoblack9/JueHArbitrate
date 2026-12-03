# M2.0 前置契约、Schema 规范与测试底座扩展执行计划（M2 Plan 1）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 完成 M2 全部前置基础——交付 M0/M1 接口兼容补丁、固化 `arbitrate-state` / `arbitrate-tools` 跨层解耦 trait、锁定 M2 外部依赖并扩展传递外部依赖黑名单门禁、扩展 Rust 测试底座与 `mcp-mock`，并将 M2 全部自有磁盘 Schema、单写者会话提交边界与测试矩阵规范入仓，经三平台原生 CI 签收后解除 M2.1（批 A）阻塞。

**Architecture:** 在当前 `main`（`a9cb9060bb3a873d669cb788add748f963fbeb79`，M0 + M1 全量已签收）基础上分 6 项独立可测任务推进：Task 1–2 完成 M0/M1 三项最小兼容补丁（`core::paths::project_mcp_json` + `canonical_project_root`、`deepseek::OwnedFileResolver`、`llm::OpenAiProvider` 无密钥省略 `Authorization` 头）；Task 3 在 `arbitrate-state` 与 `arbitrate-tools` 固化跨层解耦 trait 与 provider-neutral DTO；Task 4 锁定 M2 纯 Rust 外部依赖并扩展 `tests/dependency_graph.rs` 解析 `resolve.nodes` 检查外部传递闭包；Task 5 扩展 `tests/support/` 与 `src/bin/mcp-mock.rs`；Task 6 交付完整 `docs/m2-state-schema.md` 与 `docs/m2-test-matrix.md` 并完成本地全量门禁、三平台原生 CI 与 M2.0 归档。

**Tech Stack:** Rust `1.90.0`（`rust-toolchain.toml` 固定）· edition `2024` · `std::fs::File::try_lock`（Rust 1.89+ 稳定，无需外部文件锁 crate）· `reqwest`（`rustls-tls`）· `tokio` · `serde` / `serde_json`（禁开 `preserve_order`）· `sha2` · `regex` · `base64` · `flate2`（`rust_backend`）· `tar` · `zip`（`default-features = false, features = ["deflate"]`）· `landlock`（仅 `cfg(target_os = "linux")`）· `cargo-deny 0.20.2`。

## Global Constraints

- **工具链与锁定构建**：固定 Rust `1.90.0`（edition `2024`），全部构建、Clippy、测试和依赖审计使用 `--locked`；九个自有 workspace package 统一继承 `version = "0.1.0"` 与 `license = "MIT"`。
- **单静态二进制与纯 Rust 归档**：TLS 仅用 `rustls`；`flate2` 使用 `rust_backend`，`zip` 显式禁用默认特性（`default-features = false, features = ["deflate"]`），确认 `Cargo.lock` 不引入 `libz-sys`/`bzip2-sys`/`zstd-sys` 等 C 依赖；时间与 RFC3339 延续 M0 纯 `std` Unix 秒路线，不新增 `chrono`/`time`。
- **严格分层与外部依赖禁令**：`arbitrate-core` 零本地依赖；`arbitrate-state` 仅依赖 `arbitrate-core`；`arbitrate-tools` 仅依赖 `arbitrate-core` / `arbitrate-state` / `arbitrate-deepseek`，禁依赖 `arbitrate-llm`/`agent`/`tui`/`surfaces`；`arbitrate-core` 与 `arbitrate-state` 的外部传递闭包禁含 `reqwest`/`hyper`/`hyper-util`/`h2`/`rustls`/`tokio-rustls`/`native-tls`/`ratatui`/`crossterm`/`tokio`。
- **前缀缓存键序不变量**：workspace 禁开 `serde_json/preserve_order`，保证 `serde_json::Value` 基于 `BTreeMap` 的确定性序列化键序。
- **Rust 原生持久化与零 Go 依赖**：全部新持久化格式从 `schema_version = 1` 独立编号，数据根 `~/.arbitrate`（`$SEEK_HOME` 覆盖）与 `<project>/.arbitrate`，无 `~/.seek`/`.seek` 回退；不编译、不运行 Go 代码，保留冻结资产 `assets/webfrontend.html`、`assets/LICENSE`、`assets/NOTICE` 原字节不变。
- **GitHub 集成流程**：从同步后的 `main`（`git pull --ff-only origin main`）创建功能分支 `feat/m2-foundation-contracts`；每项任务完成后独立提交（Conventional Commits）；冻结实现 SHA 的三平台原生 CI 全绿后，将计划原件、归档快照与验收 README 一并提交，再创建目标为 `main` 的 PR，使用 merge commit 合并。

---

## 文件改动总览

| 任务 | 新建 / 修改路径 | 职责边界 |
|---|---|---|
| Task 1 | Modify: `crates/arbitrate-core/src/paths.rs`, `crates/arbitrate-core/tests/paths.rs` | `project_mcp_json`、`canonical_project_root` 与跨平台 verbatim 路径规范化 |
| Task 2 | Modify: `crates/arbitrate-deepseek/src/{resolve.rs,lib.rs}`, `crates/arbitrate-deepseek/tests/resolve.rs`, `crates/arbitrate-llm/src/openai.rs`, `crates/arbitrate-llm/tests/compatible.rs` | `OwnedFileResolver`（`Send + Sync + 'static`）与 `OpenAiProvider` 空 `api_key` 省略 `Authorization` 头 |
| Task 3 | Modify: `Cargo.lock`, `crates/arbitrate-state/{Cargo.toml,src/lib.rs}`, `crates/arbitrate-tools/{Cargo.toml,src/lib.rs}`; Create: `crates/arbitrate-state/src/{checkpoint.rs,skillmgr.rs}`, `crates/arbitrate-state/tests/contracts.rs`, `crates/arbitrate-tools/src/{spawner.rs,callbacks.rs}`, `crates/arbitrate-tools/tests/contracts.rs` | 跨层解耦 trait、provider-neutral `ToolSpec` DTO，并同步更新 `Cargo.lock` 中的本地 workspace 依赖边 |
| Task 4 | Modify: `Cargo.toml`, `Cargo.lock`, `crates/arbitrate-state/Cargo.toml`, `crates/arbitrate-tools/Cargo.toml`, `tests/dependency_graph.rs`（必要时 `deny.toml`） | 锁定 M2 纯 Rust 外部依赖（含根包 `[dev-dependencies]` 接入 `arbitrate-core`），扩展 `resolve.nodes` 外部传递依赖黑名单与 `preserve_order` 禁令 |
| Task 5 | Modify: `tests/support/mod.rs`, `src/bin/mcp-mock.rs`, `tests/mcp_mock_selftest.rs`; Create: `tests/support_selftest.rs` | `TempRoot` 复用 `canonical_project_root`、`FsEntry` 全量目录快照（含空目录与符号链接）、`ScriptedRunner` 与 `mcp-mock` 按工具名匹配及安全 EOF/错误响应 |
| Task 6 | Create: `docs/m2-state-schema.md`, `docs/m2-test-matrix.md`, `docs/archive/m2-foundation-contracts/README.md`, `docs/archive/m2-foundation-contracts/2026-12-03-m2-plan1-foundation-contracts.md`; Add at acceptance: `docs/superpowers/plans/2026-12-03-m2-plan1-foundation-contracts.md` | M2 完整磁盘 Schema / 单写者提交边界 / `--no-save` 禁写矩阵文档、测试矩阵、三平台 CI 验收与归档 |

---

### Task 1: `arbitrate-core::paths` 项目级 MCP 路径与单次物理规范化 helper

**Files:**
- Modify: `crates/arbitrate-core/src/paths.rs:56-74`
- Test: `crates/arbitrate-core/tests/paths.rs`

**Interfaces:**
- Consumes: `arbitrate_core::paths::{ROOT_DIR_NAME, project_id, project_hooks_toml}`
- Produces:
  - `pub fn project_mcp_json(abs_project: &Path) -> PathBuf`
  - `pub fn normalize_canonical_path(path: &Path) -> PathBuf`（纯函数：在 Windows 剥离 `\\?\` 与 `\\?\UNC\` 逐字前缀，POSIX 保持原样，便于跨平台单测）
  - `pub fn canonical_project_root(path: &Path) -> std::io::Result<PathBuf>`（调用 `std::fs::canonicalize` 并规范化 verbatim 前缀，供 M2 所有项目域在首次进入工作目录时执行一次）

- [x] **Step 1: 创建功能分支并核对工作区状态**

```sh
git switch main
git pull --ff-only origin main
git switch -c feat/m2-foundation-contracts
git status --short --branch --untracked-files=all
```

Expected: 位于新分支 `feat/m2-foundation-contracts`，基线为 `a9cb906`（或已同步的最新 `main`）。除分支状态行外，唯一允许的条目是 `?? docs/superpowers/plans/2026-12-03-m2-plan1-foundation-contracts.md`。该计划草稿在 Task 6 Step 6 随验收归档一并提交。

- [x] **Step 2: 先在 `crates/arbitrate-core/tests/paths.rs` 编写失败测试（RED）**

在 `crates/arbitrate-core/tests/paths.rs` 顶部导入加入 `canonical_project_root`、`normalize_canonical_path`、`project_mcp_json`，并在文件末尾追加以下测试：

```rust
#[test]
fn project_mcp_json_lives_under_dot_arbitrate() {
    let project = Path::new("/abs/path/to/project");
    assert_eq!(
        project_mcp_json(project),
        project.join(ROOT_DIR_NAME).join("mcp.json")
    );
    assert_eq!(
        project_hooks_toml(project).parent(),
        project_mcp_json(project).parent()
    );
}

#[test]
fn normalize_canonical_path_strips_windows_verbatim_prefixes() {
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\C:\Users\dev\repo")),
        PathBuf::from(r"C:\Users\dev\repo")
    );
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\UNC\server\share\repo")),
        PathBuf::from(r"\\server\share\repo")
    );
    assert_eq!(
        normalize_canonical_path(Path::new("/private/tmp/repo")),
        PathBuf::from("/private/tmp/repo")
    );
}

#[test]
fn canonical_project_root_resolves_real_directory_and_symlinks() {
    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let base =
        std::env::temp_dir().join(format!("arbitrate-paths-canonical-{}", std::process::id()));
    let _guard = CleanupDir(base.clone());
    let nested = base.join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    let dotdot = nested.join("..").join("b");
    let first = canonical_project_root(&nested).unwrap();
    let second = canonical_project_root(&dotdot).unwrap();
    assert_eq!(first, second);
    assert_eq!(project_id(&first), project_id(&second));

    #[cfg(unix)]
    {
        let link = base.join("alias-b");
        std::os::unix::fs::symlink(&nested, &link).unwrap();
        let resolved_link = canonical_project_root(&link).unwrap();
        assert_eq!(resolved_link, first);
        assert_eq!(project_id(&resolved_link), project_id(&first));
    }
}
```

- [x] **Step 3: 运行测试确认 RED 失败**

Run: `cargo test -p arbitrate-core --locked --test paths`
Expected: FAIL（编译报错，找不到 `project_mcp_json`、`normalize_canonical_path`、`canonical_project_root`）。

- [x] **Step 4: 在 `crates/arbitrate-core/src/paths.rs` 实现最小代码（GREEN）**

在 `crates/arbitrate-core/src/paths.rs` 的 `project_hooks_toml` 之后新增：

```rust
/// 项目级 MCP 配置文件：<project>/.arbitrate/mcp.json（在项目内，启动前须经信任门控）。
pub fn project_mcp_json(abs_project: &Path) -> PathBuf {
    abs_project.join(ROOT_DIR_NAME).join("mcp.json")
}

/// 剥离 Windows `std::fs::canonicalize` 产生的 `\\?\` 与 `\\?\UNC\` 逐字前缀，
/// 避免与常规绝对路径在 `project_id` 逐字节哈希时产生不同标识。
pub fn normalize_canonical_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(local) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(local);
    }
    path.to_path_buf()
}

/// 将工作目录解析为规范化物理路径（解析符号链接与 `..`，并去除 Windows 逐字前缀）。
/// M2 所有项目域调用方在首次进入项目时调用一次，再传入 `project_id` / `Paths::project_*`。
pub fn canonical_project_root(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    Ok(normalize_canonical_path(&canonical))
}
```

- [x] **Step 5: 格式化并运行测试确认通过**

Run:
```sh
cargo fmt --all
cargo test -p arbitrate-core --locked --test paths
cargo clippy -p arbitrate-core --lib --test paths --locked -- -D warnings
```
Expected: `paths` 全部用例 PASS，Clippy 0 warnings（说明：`arbitrate-core` 既有 M0 测试 `config.rs`/`i18n.rs` 存在历史 lint，按 M1 既定口径对受影响目标运行严格 Clippy）。

- [x] **Step 6: 提交 Task 1**

```sh
git add crates/arbitrate-core/src/paths.rs crates/arbitrate-core/tests/paths.rs
git commit -m "feat(core): 新增项目级 MCP 路径与物理根规范化辅助"
```

---

### Task 2: `arbitrate-deepseek::OwnedFileResolver` 与 `arbitrate-llm::OpenAiProvider` 无密钥本地端点补丁

**Files:**
- Modify: `crates/arbitrate-deepseek/src/resolve.rs`
- Modify: `crates/arbitrate-deepseek/src/lib.rs`
- Test: `crates/arbitrate-deepseek/tests/resolve.rs`
- Modify: `crates/arbitrate-llm/src/openai.rs:88-101`
- Test: `crates/arbitrate-llm/tests/compatible.rs`

**Interfaces:**
- Consumes: `arbitrate_deepseek::resolve::{FileUploader, FileResolver, resolve_files}`, `arbitrate_llm::{OpenAiProvider, CompatibleProvider}`
- Produces:
  - `arbitrate_deepseek::resolve::OwnedFileLoader = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>`
  - `arbitrate_deepseek::resolve::OwnedFileClock = Arc<dyn Fn() -> i64 + Send + Sync>`
  - `arbitrate_deepseek::resolve::OwnedFileResolver`（实现 `Send + Sync + 'static`，方法 `new(load, upload, now) -> Self`）
  - `arbitrate_deepseek::resolve::resolve_files_owned(messages: &[Message], resolver: Option<&OwnedFileResolver>, cancel: &mut watch::Receiver<bool>) -> Vec<Message>`（并由 `arbitrate_deepseek` crate 根 re-export）
  - `arbitrate_llm::OpenAiProvider` 在 `api_key.is_empty()` 时省略 `Authorization` 请求头

- [x] **Step 1: 为 `OwnedFileResolver` 与无密钥 `CompatibleProvider` 编写失败测试（RED）**

在 `crates/arbitrate-deepseek/tests/resolve.rs` 追加：

```rust
#[tokio::test]
async fn owned_file_resolver_is_send_sync_static_and_reuses_cache_across_turns() {
    use std::sync::Arc;

    use arbitrate_deepseek::{OwnedFileResolver, resolve_files_owned};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}
    assert_send_sync_static::<OwnedFileResolver>();

    let uploader = Arc::new(Uploader(AtomicUsize::new(0)));
    let time = Arc::new(AtomicI64::new(10));
    let clock_time = Arc::clone(&time);
    let resolver = Arc::new(OwnedFileResolver::new(
        Some(Arc::new(|_: &str| Ok(b"doc".to_vec()))),
        Some(uploader.clone()),
        Some(Arc::new(move || clock_time.load(Ordering::Relaxed))),
    ));

    let (_tx, mut cancel) = watch::channel(false);
    let mut other_cancel = cancel.clone();
    let input_default = history("");
    let input_alias = history(FILE_PURPOSE_TEXT_RECOGNITION);
    // 并发两路共享同一 Arc<OwnedFileResolver> 应合并为单次上传
    let (turn1_a, turn1_b) = tokio::join!(
        resolve_files_owned(&input_default, Some(resolver.as_ref()), &mut cancel),
        resolve_files_owned(&input_alias, Some(resolver.as_ref()), &mut other_cancel),
    );
    assert_eq!(turn1_a, turn1_b);
    assert_eq!(turn1_a[0].files[0].file_id, "file-1");
    assert_eq!(turn1_a[0].files[0].expires_at, 50);
    assert_eq!(uploader.0.load(Ordering::Relaxed), 1);

    // 跨 turn 复用内存缓存，不重复上传
    let turn2 = resolve_files_owned(&input_default, Some(resolver.as_ref()), &mut cancel).await;
    assert_eq!(turn2[0].files[0].file_id, "file-1");
    assert_eq!(uploader.0.load(Ordering::Relaxed), 1);

    // 过期后重新上传
    time.store(50, Ordering::Relaxed);
    let turn3 = resolve_files_owned(&input_default, Some(resolver.as_ref()), &mut cancel).await;
    assert_eq!(turn3[0].files[0].file_id, "file-2");
    assert_eq!(uploader.0.load(Ordering::Relaxed), 2);

    // 已取消上下文触发降级注记而非发起新上传
    let (cancel_tx, mut cancelled) = watch::channel(true);
    let _keep_tx = cancel_tx;
    let fresh_resolver = OwnedFileResolver::new(
        Some(Arc::new(|_: &str| Ok(b"doc".to_vec()))),
        Some(uploader.clone()),
        Some(Arc::new(|| 10)),
    );
    let cancelled_out =
        resolve_files_owned(&input_default, Some(&fresh_resolver), &mut cancelled).await;
    assert!(cancelled_out[0].files.is_empty());
    assert!(cancelled_out[0].content.contains("附件不可用"));
    assert_eq!(uploader.0.load(Ordering::Relaxed), 2);

    // 无上传器车道：活跃 file_id 透传，过期/缺失资产降级注记不 panic
    let read_only_resolver = OwnedFileResolver::new(None, None, Some(Arc::new(|| 10)));
    let mut mixed = history("");
    mixed[0].files.push(FilePart {
        asset: "live.pdf".into(),
        file_id: "live-id".into(),
        expires_at: 100,
        purpose: FILE_PURPOSE_TEXT_RECOGNITION.into(),
    });
    let degraded = resolve_files_owned(&mixed, Some(&read_only_resolver), &mut cancel).await;
    assert_eq!(degraded[0].files.len(), 1);
    assert_eq!(degraded[0].files[0].file_id, "live-id");
    assert!(
        degraded[0]
            .content
            .contains("[file: scan.pdf — 附件不可用: no Files API upload path on this lane]")
    );
}
```

在 `crates/arbitrate-llm/tests/compatible.rs` 追加：

```rust
#[tokio::test]
async fn keyless_compatible_endpoint_omits_authorization_header() {
    let server = MockHttp::start(vec![Reply::Sse {
        chunks: vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"local-ok\"},\"finish_reason\":\"stop\"}]}\n\n"
                .into(),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }]);
    let inner = OpenAiProvider::with_options(
        String::new(),
        Url::parse(&format!("http://{}{TARGET}", server.addr)).unwrap(),
        TransportClient::new(HeaderMap::new(), false).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    let compatible = CompatibleProvider::new("local-ollama".into(), inner);
    let provider: &dyn Provider = &compatible;
    let (_sender, cancel) = watch::channel(false);
    let request = request();
    let mut events = timeout(WAIT, provider.chat_stream(&request, cancel))
        .await
        .expect("stream startup timed out")
        .expect("stream startup failed");

    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TextDelta(text)) if text == "local-ok"));
    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TurnDone(done)) if done.finish_reason == "stop"));
    assert!(timeout(WAIT, events.recv()).await.unwrap().is_none());

    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let entry = &recorded[0];
    assert!(
        !entry.headers.iter().any(|(key, _)| key == "authorization"),
        "expected no Authorization header for empty api_key, got {:?}",
        entry.headers
    );
    assert!(
        entry
            .headers
            .iter()
            .any(|(key, value)| key == "x-opencode-session" && value == b"fixture-session")
    );
}
```

- [x] **Step 2: 运行两项测试确认 RED 失败**

Run:
```sh
cargo test -p arbitrate-deepseek --locked --test resolve owned_file_resolver
cargo test -p arbitrate-llm --locked --test compatible keyless_compatible_endpoint_omits_authorization_header
```
Expected:
- `arbitrate-deepseek`: 编译失败（找不到 `OwnedFileResolver` / `resolve_files_owned`）。
- `arbitrate-llm`: 运行失败（收到 `authorization: Bearer ` 导致断言失败）。

- [x] **Step 3: 实现 `OwnedFileResolver`（与 `FileResolver<'a>` 共用内部核心逻辑）及 `OpenAiProvider` 空 key 跳过认证头（GREEN）**

1. 在 `crates/arbitrate-deepseek/src/resolve.rs` 中抽取私有 `ResolverParts<'a>` 与 `resolve_messages_with`，保留既有 `FileResolver<'a>` 与 `resolve_files` 签名不变，新增：

```rust
pub type OwnedFileLoader = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;
pub type OwnedFileClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Owned, `Send + Sync + 'static` file resolver suitable for long-lived `AgentConfig`.
pub struct OwnedFileResolver {
    load: Option<OwnedFileLoader>,
    upload: Option<Arc<dyn FileUploader>>,
    now: Option<OwnedFileClock>,
    cache: Mutex<UploadCache>,
}

impl OwnedFileResolver {
    pub fn new(
        load: Option<OwnedFileLoader>,
        upload: Option<Arc<dyn FileUploader>>,
        now: Option<OwnedFileClock>,
    ) -> Self {
        Self {
            load,
            upload,
            now,
            cache: Mutex::new(HashMap::new()),
        }
    }
}

struct ResolverParts<'a> {
    cache: &'a Mutex<UploadCache>,
    load: Option<&'a FileLoader<'a>>,
    upload: Option<&'a dyn FileUploader>,
    now: Option<&'a FileClock<'a>>,
}

impl ResolverParts<'_> {
    async fn materialize(
        &self,
        part: &mut FilePart,
        now: i64,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), String> {
        if part.asset.is_empty() {
            return Err("file part has neither a live file_id nor an asset to re-upload".into());
        }
        let (Some(load), Some(upload)) = (self.load, self.upload) else {
            return Err("no Files API upload path on this lane".into());
        };
        let purpose = if part.purpose.is_empty() {
            FILE_PURPOSE_TEXT_RECOGNITION
        } else {
            &part.purpose
        };
        let file = loop {
            let slot = {
                let mut guard = self
                    .cache
                    .lock()
                    .map_err(|_| "file upload cache unavailable")?;
                let slot = guard
                    .entry((part.asset.clone(), purpose.to_owned()))
                    .or_default();
                if slot
                    .get()
                    .is_some_and(|file| is_expired(file.expires_at, now))
                {
                    *slot = Arc::default();
                }
                Arc::clone(slot)
            };
            let mut upload_cancel = cancel.clone();
            let file = until_cancelled(
                cancel,
                slot.get_or_try_init(|| async {
                    let request = FileUploadRequest {
                        filename: part.asset.clone(),
                        data: load(&part.asset)?,
                        purpose: purpose.to_owned(),
                    };
                    let object = upload
                        .upload(&request, &mut upload_cancel)
                        .await
                        .map_err(|error| error.to_string())?;
                    if object.id.is_empty() {
                        return Err("upload returned no file id".into());
                    }
                    if is_expired(object.expires_at, now) {
                        return Err("upload returned an expired file id".into());
                    }
                    Ok::<_, String>(FileRef {
                        id: object.id,
                        expires_at: object.expires_at,
                    })
                }),
            )
            .await
            .map_err(|_| Error::Cancelled.to_string())??;
            if !is_expired(file.expires_at, now) {
                break file.clone();
            }
        };
        part.file_id.clone_from(&file.id);
        part.expires_at = file.expires_at;
        part.purpose = purpose.to_owned();
        Ok(())
    }
}

async fn resolve_messages_with(
    messages: &[Message],
    parts: Option<ResolverParts<'_>>,
    cancel: &mut watch::Receiver<bool>,
) -> Vec<Message> {
    let now = parts
        .as_ref()
        .and_then(|resolver| resolver.now)
        .map_or_else(unix_seconds, |clock| clock());
    let mut output = messages.to_vec();
    for message in &mut output {
        for mut part in std::mem::take(&mut message.files) {
            if !part.file_id.is_empty() && !is_expired(part.expires_at, now) {
                message.files.push(part);
                continue;
            }
            let result = match &parts {
                Some(resolver) => resolver.materialize(&mut part, now, cancel).await,
                None => Err("no file resolver wired".into()),
            };
            match result {
                Ok(()) => message.files.push(part),
                Err(reason) => {
                    let name = if part.asset.is_empty() {
                        "?"
                    } else {
                        &part.asset
                    };
                    let _ = write!(message.content, "\n\n[file: {name} — 附件不可用: {reason}]");
                }
            }
        }
    }
    output
}

/// Return a request copy using an owned resolver, keeping live IDs and annotating failures in-band.
pub async fn resolve_files_owned(
    messages: &[Message],
    resolver: Option<&OwnedFileResolver>,
    cancel: &mut watch::Receiver<bool>,
) -> Vec<Message> {
    let parts = resolver.map(|resolver| ResolverParts {
        cache: &resolver.cache,
        load: resolver.load.as_deref().map(|load| load as &FileLoader<'_>),
        upload: resolver.upload.as_deref(),
        now: resolver.now.as_deref().map(|clock| clock as &FileClock<'_>),
    });
    resolve_messages_with(messages, parts, cancel).await
}
```

并让既有 `resolve_files` 直接委托 `resolve_messages_with`（消除重复实现）：

```rust
pub async fn resolve_files(
    messages: &[Message],
    resolver: Option<&FileResolver<'_>>,
    cancel: &mut watch::Receiver<bool>,
) -> Vec<Message> {
    let parts = resolver.map(|resolver| ResolverParts {
        cache: &resolver.cache,
        load: resolver.load,
        upload: resolver.upload,
        now: resolver.now,
    });
    resolve_messages_with(messages, parts, cancel).await
}
```

2. 在 `crates/arbitrate-deepseek/src/lib.rs` 更新导出：

```rust
pub use resolve::{
    FileResolver, OwnedFileClock, OwnedFileLoader, OwnedFileResolver, resolve_files,
    resolve_files_owned, without_files,
};
```

3. 在 `crates/arbitrate-llm/src/openai.rs:93-99` 将 `.bearer_auth(&self.api_key)` 改为条件附加：

```rust
let mut builder = self
    .transport
    .openai_request(self.endpoint.clone(), &request.session_id)
    .header(header::CONTENT_TYPE, "application/json");
if !self.api_key.is_empty() {
    builder = builder.bearer_auth(&self.api_key);
}
let builder = builder.body(body);
sse::open(builder, cancel, StreamState::default()).await
```

- [x] **Step 4: 格式化并运行两 crate 全部测试与 Clippy**

Run:
```sh
cargo fmt --all
cargo test -p arbitrate-deepseek --locked
cargo test -p arbitrate-llm --locked
cargo clippy -p arbitrate-deepseek -p arbitrate-llm --all-targets --locked -- -D warnings
```
Expected: `arbitrate-deepseek` 与 `arbitrate-llm` 全部离线测试通过，Clippy 0 warnings。

- [x] **Step 5: 提交 Task 2**

```sh
git add crates/arbitrate-deepseek/src/resolve.rs crates/arbitrate-deepseek/src/lib.rs crates/arbitrate-deepseek/tests/resolve.rs crates/arbitrate-llm/src/openai.rs crates/arbitrate-llm/tests/compatible.rs
git commit -m "feat(providers): 新增 OwnedFileResolver 并支持 OpenAiProvider 无密钥本地端点"
```

---

### Task 3: 跨层解耦接口定义（`arbitrate-state` & `arbitrate-tools` trait 与 DTO 契约）

**Files:**
- Modify: `Cargo.lock`
- Modify: `crates/arbitrate-state/Cargo.toml`
- Modify: `crates/arbitrate-state/src/lib.rs`
- Create: `crates/arbitrate-state/src/checkpoint.rs`
- Create: `crates/arbitrate-state/src/skillmgr.rs`
- Test: `crates/arbitrate-state/tests/contracts.rs`
- Modify: `crates/arbitrate-tools/Cargo.toml`
- Modify: `crates/arbitrate-tools/src/lib.rs`
- Create: `crates/arbitrate-tools/src/spawner.rs`
- Create: `crates/arbitrate-tools/src/callbacks.rs`
- Test: `crates/arbitrate-tools/tests/contracts.rs`

**Interfaces:**
- Consumes: `arbitrate_core`, `serde`, `serde_json`, `tokio`（第三方版本均已在现有 `Cargo.lock` 锁定，仅刷新两个 workspace 包的依赖边条目）
- Produces:
  - `arbitrate_state::checkpoint::{ChangeKind, ActionSummary}`
  - `arbitrate_state::skillmgr::{FetchError, GitFetchRequest, GitFetchResult, GitFetcher, TarballFetcher}`（纯同步 trait，保持 `arbitrate-state` 零网络与零异步运行时依赖）
  - `arbitrate_tools::spawner::{SpawnError, SpawnFuture, SpawnRequest, SpawnResult, AgentSpawner}`（占位 trait，签名不引用上层 agent 类型）
  - `arbitrate_tools::callbacks::{ToolSpec, ApprovalRequest, ApprovalDecision, ApprovalFuture, ApprovalCallback, QuestionOption, AskQuestion, AskAnswer, AskUserFuture, AskUserCallback, Snapshotter, CostSink}`（`ToolSpec` 为 provider-neutral 只读 DTO，避免 `arbitrate-tools` 依赖 `arbitrate-llm`）

- [x] **Step 1: 声明 `arbitrate-state` / `arbitrate-tools` 依赖并增量同步 `Cargo.lock` 本地依赖边**

更新 `crates/arbitrate-state/Cargo.toml`：

```toml
[package]
name = "arbitrate-state"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
arbitrate-core = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
sha2 = { workspace = true }
```

更新 `crates/arbitrate-tools/Cargo.toml`：

```toml
[package]
name = "arbitrate-tools"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
arbitrate-core = { workspace = true }
arbitrate-state = { workspace = true }
arbitrate-deepseek = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
tokio = { workspace = true }
```

增量刷新 `Cargo.lock` 中的本地 workspace 包依赖条目，并核对没有引入或变更任何第三方 crate 版本：

```sh
cargo metadata --format-version 1 > /dev/null
git diff Cargo.lock
```

Expected: `git diff Cargo.lock` 仅在 `arbitrate-state` 与 `arbitrate-tools` 两个本地包条目下新增既有依赖边，无任何第三方 crate 版本变化。

- [x] **Step 2: 编写两份契约编译与行为测试（RED）**

创建 `crates/arbitrate-state/tests/contracts.rs`：

```rust
use std::path::Path;
use std::sync::Arc;

use arbitrate_state::checkpoint::{ActionSummary, ChangeKind};
use arbitrate_state::skillmgr::{
    FetchError, GitFetchRequest, GitFetchResult, GitFetcher, TarballFetcher,
};

struct StubFetcher;

impl TarballFetcher for StubFetcher {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if url.starts_with("https://") {
            Ok(b"stub-archive".to_vec())
        } else {
            Err(FetchError::new("unsupported scheme"))
        }
    }
}

impl GitFetcher for StubFetcher {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        Ok(GitFetchResult {
            checkout_dir: request.dest_dir.clone(),
            resolved_commit: "0123456789abcdef".into(),
        })
    }
}

#[test]
fn state_decoupling_traits_are_object_safe_and_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ActionSummary>();
    assert_send_sync::<Arc<dyn TarballFetcher>>();
    assert_send_sync::<Arc<dyn GitFetcher>>();

    let summary = ActionSummary {
        kind: ChangeKind::Edit,
        label: "edit src/lib.rs".into(),
    };
    let json = serde_json::to_string(&summary).unwrap();
    let decoded: ActionSummary = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, summary);

    let fetcher: Arc<dyn TarballFetcher> = Arc::new(StubFetcher);
    assert_eq!(
        fetcher
            .fetch("https://example.invalid/skill.tar.gz")
            .unwrap(),
        b"stub-archive"
    );
    assert!(
        fetcher
            .fetch("http://example.invalid/skill.tar.gz")
            .is_err()
    );

    let git: Arc<dyn GitFetcher> = Arc::new(StubFetcher);
    let result = git
        .fetch_repo(&GitFetchRequest {
            url: "https://example.invalid/repo.git".into(),
            subpath: Some("skills/demo".into()),
            dest_dir: Path::new("/tmp/stage").to_path_buf(),
        })
        .unwrap();
    assert_eq!(result.resolved_commit, "0123456789abcdef");
}
```

创建 `crates/arbitrate-tools/tests/contracts.rs`：

```rust
use std::path::Path;
use std::sync::{Arc, Mutex};

use arbitrate_state::checkpoint::{ActionSummary, ChangeKind};
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest, AskAnswer, AskQuestion,
    AskUserCallback, AskUserFuture, CostSink, QuestionOption, Snapshotter, ToolSpec,
};
use arbitrate_tools::spawner::{AgentSpawner, SpawnFuture, SpawnRequest, SpawnResult};
use serde_json::json;

struct StubCallbacks {
    costs: Mutex<Vec<f64>>,
    snapped: Mutex<Vec<String>>,
}

impl ApprovalCallback for StubCallbacks {
    fn approve<'a>(&'a self, _request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async { Ok(ApprovalDecision::AllowOnce) })
    }
}

impl AskUserCallback for StubCallbacks {
    fn ask<'a>(&'a self, _questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async {
            Ok(vec![AskAnswer {
                chosen_ids: vec!["opt-a".into()],
                free_text: String::new(),
                cancelled: false,
            }])
        })
    }
}

impl Snapshotter for StubCallbacks {
    fn snapshot_file(&self, path: &Path) -> Result<(), String> {
        self.snapped
            .lock()
            .unwrap()
            .push(format!("pre:{}", path.display()));
        Ok(())
    }

    fn finalise_snapshot(&self, path: &Path, after_bytes: &[u8]) -> Result<(), String> {
        self.snapped
            .lock()
            .unwrap()
            .push(format!("post:{}:{}", path.display(), after_bytes.len()));
        Ok(())
    }

    fn record_git_checkpoint(&self, summary: &ActionSummary) -> Result<(), String> {
        self.snapped
            .lock()
            .unwrap()
            .push(format!("git:{:?}:{}", summary.kind, summary.label));
        Ok(())
    }
}

impl CostSink for StubCallbacks {
    fn record_flat_cost(&self, usd: f64) {
        self.costs.lock().unwrap().push(usd);
    }
}

struct StubSpawner;

impl AgentSpawner for StubSpawner {
    fn spawn<'a>(&'a self, request: SpawnRequest) -> SpawnFuture<'a> {
        Box::pin(async move {
            Ok(SpawnResult {
                subagent_id: "sub-1".into(),
                output: format!("echo:{}", request.prompt),
            })
        })
    }
}

#[tokio::test]
async fn tools_decoupling_traits_and_provider_neutral_dto_work() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ToolSpec>();
    assert_send_sync::<Arc<dyn ApprovalCallback>>();
    assert_send_sync::<Arc<dyn AskUserCallback>>();
    assert_send_sync::<Arc<dyn Snapshotter>>();
    assert_send_sync::<Arc<dyn CostSink>>();
    assert_send_sync::<Arc<dyn AgentSpawner>>();

    let spec = ToolSpec {
        name: "read".into(),
        description: "Read file".into(),
        schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    };
    let encoded = serde_json::to_string(&spec).unwrap();
    assert!(encoded.contains(r#""name":"read""#));

    let stub = Arc::new(StubCallbacks {
        costs: Mutex::new(Vec::new()),
        snapped: Mutex::new(Vec::new()),
    });
    let approval: Arc<dyn ApprovalCallback> = stub.clone();
    let decision = approval
        .approve(&ApprovalRequest {
            kind: "write".into(),
            path: Some(Path::new("src/lib.rs").to_path_buf()),
            command: None,
            diff: Some("+line".into()),
            summary: "write file".into(),
        })
        .await
        .unwrap();
    assert_eq!(decision, ApprovalDecision::AllowOnce);

    let ask: Arc<dyn AskUserCallback> = stub.clone();
    let answers = ask
        .ask(&[AskQuestion {
            id: "q1".into(),
            header: Some("Confirm".into()),
            prompt: "Choose".into(),
            multi_select: false,
            options: vec![
                QuestionOption {
                    id: "opt-a".into(),
                    label: "A".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    id: "opt-b".into(),
                    label: "B".into(),
                    description: None,
                    preview: None,
                },
            ],
        }])
        .await
        .unwrap();
    assert_eq!(answers[0].chosen_ids, vec!["opt-a"]);

    let snap: Arc<dyn Snapshotter> = stub.clone();
    snap.snapshot_file(Path::new("a.txt")).unwrap();
    snap.finalise_snapshot(Path::new("a.txt"), b"ok").unwrap();
    snap.record_git_checkpoint(&ActionSummary {
        kind: ChangeKind::Write,
        label: "write a.txt".into(),
    })
    .unwrap();
    assert_eq!(stub.snapped.lock().unwrap().len(), 3);

    let cost: Arc<dyn CostSink> = stub.clone();
    cost.record_flat_cost(0.01);
    assert_eq!(*stub.costs.lock().unwrap(), vec![0.01]);

    let spawner: Arc<dyn AgentSpawner> = Arc::new(StubSpawner);
    let spawned = spawner
        .spawn(SpawnRequest {
            agent_type: "research".into(),
            prompt: "inspect".into(),
            model: None,
            max_turns: Some(4),
        })
        .await
        .unwrap();
    assert_eq!(spawned.output, "echo:inspect");
}
```

- [x] **Step 3: 运行两份测试确认 RED 失败**

Run:
```sh
cargo test -p arbitrate-state --locked --test contracts
cargo test -p arbitrate-tools --locked --test contracts
```
Expected: FAIL（模块尚不存在）。

- [x] **Step 4: 实现 `arbitrate-state` 与 `arbitrate-tools` 跨层解耦模块（GREEN）**

创建 `crates/arbitrate-state/src/checkpoint.rs`：

```rust
//! Checkpoint domain types decoupled from upper permission policies.

use serde::{Deserialize, Serialize};

/// State-layer classification of a destructive action that may trigger a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Write,
    Edit,
    MutatingBash,
}

/// Summary passed by upper layers when requesting a turn-level git checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSummary {
    pub kind: ChangeKind,
    pub label: String,
}
```

创建 `crates/arbitrate-state/src/skillmgr.rs`：

```rust
//! Network-free skill source fetcher traits injected by upper layers.

use std::fmt;
use std::path::PathBuf;

/// Error returned by an injected skill archive or git repository fetcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    message: String,
}

impl FetchError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

/// Synchronous archive download boundary so `arbitrate-state` remains network-free.
pub trait TarballFetcher: Send + Sync {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError>;
}

/// Request to fetch a git-backed skill source into a staging directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFetchRequest {
    pub url: String,
    pub subpath: Option<String>,
    pub dest_dir: PathBuf,
}

/// Resolved git checkout metadata returned by [`GitFetcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFetchResult {
    pub checkout_dir: PathBuf,
    pub resolved_commit: String,
}

/// Synchronous git fetch boundary injected by upper layers or tests.
pub trait GitFetcher: Send + Sync {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError>;
}
```

更新 `crates/arbitrate-state/src/lib.rs`：

```rust
//! Persistent state and domain operations (depends only on `arbitrate-core`).

pub mod checkpoint;
pub mod skillmgr;
```

创建 `crates/arbitrate-tools/src/spawner.rs`：

```rust
//! Placeholder subagent spawner trait (implemented by `arbitrate-agent` in M4).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

/// Request passed across the tools-to-agent boundary without referencing agent types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub agent_type: String,
    pub prompt: String,
    pub model: Option<String>,
    pub max_turns: Option<u32>,
}

/// Result returned when a subagent completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnResult {
    pub subagent_id: String,
    pub output: String,
}

/// Failure raised while spawning or executing a subagent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnError {
    message: String,
}

impl SpawnError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpawnError {}

pub type SpawnFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SpawnResult, SpawnError>> + Send + 'a>>;

/// Injected subagent spawner boundary. M2 defines the trait only; M4 wires it.
pub trait AgentSpawner: Send + Sync {
    fn spawn<'a>(&'a self, request: SpawnRequest) -> SpawnFuture<'a>;
}
```

创建 `crates/arbitrate-tools/src/callbacks.rs`：

```rust
//! Cross-layer callback traits and provider-neutral tool schema DTO.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use arbitrate_state::checkpoint::ActionSummary;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Provider-neutral frozen tool definition owned by `arbitrate-tools`.
/// `arbitrate-agent` projects this DTO into DeepSeek or generic `arbitrate-llm` wire types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// Interactive permission approval payload surfaced to UI or test callbacks.
/// Mirrors `permission::Action` structured context (`kind`, optional `path`/`command`, `diff`, `summary`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub kind: String,
    pub path: Option<PathBuf>,
    pub command: Option<String>,
    pub diff: Option<String>,
    pub summary: String,
}

/// Decision returned by an [`ApprovalCallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowKindForSession,
    Deny { reason: Option<String> },
}

pub type ApprovalFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ApprovalDecision, String>> + Send + 'a>>;

pub trait ApprovalCallback: Send + Sync {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a>;
}

/// Single selectable option in an [`AskQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
}

/// Structured user question passed to [`AskUserCallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuestion {
    pub id: String,
    pub header: Option<String>,
    pub prompt: String,
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

/// Structured response for a single [`AskQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskAnswer {
    pub chosen_ids: Vec<String>,
    pub free_text: String,
    pub cancelled: bool,
}

pub type AskUserFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<AskAnswer>, String>> + Send + 'a>>;

pub trait AskUserCallback: Send + Sync {
    fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a>;
}

/// File-CAS and turn-level git checkpoint hooks injected into mutating tools.
pub trait Snapshotter: Send + Sync {
    fn snapshot_file(&self, path: &Path) -> Result<(), String>;
    fn finalise_snapshot(&self, path: &Path, after_bytes: &[u8]) -> Result<(), String>;
    fn record_git_checkpoint(&self, summary: &ActionSummary) -> Result<(), String>;
}

/// Flat-rate API cost reporting hook (wired to `arbitrate_core::cache::Tracker`).
pub trait CostSink: Send + Sync {
    fn record_flat_cost(&self, usd: f64);
}
```

更新 `crates/arbitrate-tools/src/lib.rs`：

```rust
//! Tool contracts, permission/askuser policies, runtime helpers, and tool implementations.

pub mod callbacks;
pub mod spawner;
```

- [x] **Step 5: 格式化并运行测试与依赖图检查确认 GREEN**

Run:
```sh
cargo fmt --all
cargo test -p arbitrate-state --locked --test contracts
cargo test -p arbitrate-tools --locked --test contracts
cargo test --locked --test dependency_graph
cargo clippy -p arbitrate-state -p arbitrate-tools --all-targets --locked -- -D warnings
```
Expected: 全部 PASS，Clippy 0 warnings，`Cargo.lock` 与 Step 1 一致无新增漂移。

- [x] **Step 6: 提交 Task 3**

```sh
git add Cargo.lock crates/arbitrate-state crates/arbitrate-tools
git commit -m "feat(m2): 固化 state 与 tools 跨层解耦接口与工具 DTO"
```

---

### Task 4: 外部依赖审定锁定与 `tests/dependency_graph.rs` 外部传递依赖黑名单门禁

**Files:**
- Modify: `Cargo.toml`
- Modify: `Cargo.lock`
- Modify: `crates/arbitrate-state/Cargo.toml`
- Modify: `crates/arbitrate-tools/Cargo.toml`
- Modify: `tests/dependency_graph.rs`
- Modify (仅在 `cargo deny` 需显式记录可接受宽松许可例外时): `deny.toml`

**Interfaces:**
- Consumes: `cargo metadata --locked --format-version 1`、`cargo deny --workspace --locked check`
- Produces:
  - 锁定 M2 纯 Rust 外部依赖（无 C 归档依赖，无 `chrono`/`time`，禁开 `serde_json/preserve_order`）
  - `tests/dependency_graph.rs` 新增 `resolve.nodes` 外部传递依赖黑名单检查与 `serde_json/preserve_order` 禁令（含正反例单测）

- [x] **Step 1: 更新工作区与 crate `Cargo.toml` 依赖并生成锁定 `Cargo.lock`**

1. 在根 `Cargo.toml` 的 `[workspace.dependencies]` 更新/新增，并在根包的 `[dev-dependencies]` 接入 `arbitrate-core = { workspace = true }`（供 Task 5 的 `tests/support/mod.rs` 直接复用 `canonical_project_root`，避免根测试重复实现路径规范化）：

```toml
# [workspace.dependencies]
tokio = { version = "1", features = ["macros", "sync", "time", "rt", "process", "io-util", "fs", "signal"] }
regex = "1"
base64 = "0.22"
flate2 = { version = "1", default-features = false, features = ["rust_backend"] }
tar = "0.4"
zip = { version = "2", default-features = false, features = ["deflate"] }
landlock = "0.4"

# [dev-dependencies]（根包）
arbitrate-core = { workspace = true }
```

2. 在 `crates/arbitrate-state/Cargo.toml` 的 `[dependencies]` 新增：

```toml
base64 = { workspace = true }
flate2 = { workspace = true }
tar = { workspace = true }
zip = { workspace = true }
```

3. 在 `crates/arbitrate-tools/Cargo.toml` 的 `[dependencies]` 新增，并追加仅限 Linux 的 `landlock`：

```toml
base64 = { workspace = true }
regex = { workspace = true }
reqwest = { workspace = true }

[target.'cfg(target_os = "linux")'.dependencies]
landlock = { workspace = true }
```

4. 沿用 Task 3 Step 1 方式先用 `cargo metadata --format-version 1` 增量解析新增依赖（保留既有 M0/M1 锁定版本不动），再严格以 `--locked` 执行工作区检查，并核查零 C 归档 sys crate 与 `cargo-deny`：

```sh
cargo metadata --format-version 1 > /dev/null
git diff --stat Cargo.lock
cargo check --workspace --locked
```

核查 `Cargo.lock` 不含 C 压缩库（预期无任何输出）：

```sh
rg '^name = "(libz-sys|bzip2-sys|zstd-sys|openssl-sys)"' Cargo.lock || true
```

运行依赖审计（若本机已安装 `cargo-deny 0.20.2`；否则在 Linux CI 复验）：

```sh
cargo deny --workspace --locked check
```

> 若 `zip`/`landlock` 的某个纯 Rust 传递 crate 触发许可检查，仅允许核对上游 `Cargo.toml` 确认属宽松开源许可后在 `deny.toml` 添加精确版本例外；若发现 C 依赖或 copyleft 许可，立即调整 feature 集并重锁。

- [x] **Step 2: 扩展 `tests/dependency_graph.rs` 增加 `resolve.nodes` 外部传递黑名单与 `preserve_order` 禁令（先写测试与校验函数）**

在 `tests/dependency_graph.rs` 中新增以下常量、纯函数与测试（覆盖真实工作区 + 合成正反例）：

```rust
const FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS: &[&str] = &[
    "reqwest",
    "hyper",
    "hyper-util",
    "h2",
    "rustls",
    "tokio-rustls",
    "native-tls",
    "ratatui",
    "crossterm",
    "tokio",
    "landlock",
];

fn resolved_external_closures(meta: &serde_json::Value) -> BTreeMap<String, BTreeSet<String>> {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    let member_ids: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    let nodes: BTreeMap<&str, Vec<&str>> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            let id = n["id"].as_str().unwrap();
            let deps = n["deps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["pkg"].as_str().unwrap())
                .collect();
            (id, deps)
        })
        .collect();

    let mut closures = BTreeMap::new();
    for member_id in &member_ids {
        let member_name = id_to_name[member_id].to_string();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        queue.push_back(member_id);
        while let Some(cur) = queue.pop_front() {
            for next in nodes.get(cur).cloned().unwrap_or_default() {
                if seen.insert(next) {
                    queue.push_back(next);
                }
            }
        }
        let external: BTreeSet<String> = seen
            .into_iter()
            .filter(|id| !member_ids.contains(id))
            .map(|id| id_to_name[id].to_string())
            .collect();
        closures.insert(member_name, external);
    }
    closures
}

fn check_forbidden_external(
    closures: &BTreeMap<String, BTreeSet<String>>,
    pure_members: &[&str],
    forbidden: &[&str],
) -> Vec<(String, String)> {
    let mut hits = Vec::new();
    for member in pure_members {
        let deps = closures
            .get(*member)
            .unwrap_or_else(|| panic!("missing workspace member in resolve graph: {member}"));
        for bad in forbidden {
            if deps.contains(*bad) {
                hits.push(((*member).to_string(), (*bad).to_string()));
            }
        }
    }
    hits
}

fn serde_json_has_preserve_order(meta: &serde_json::Value) -> bool {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| id_to_name.get(n["id"].as_str().unwrap()) == Some(&"serde_json"))
        .any(|n| {
            n["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f.as_str() == Some("preserve_order"))
        })
}

#[test]
fn real_workspace_core_and_state_have_no_forbidden_external_deps_or_preserve_order() {
    for extra in [&[][..], &["--all-features"][..]] {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["metadata", "--locked", "--format-version", "1"])
            .args(extra);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "cargo metadata {extra:?} failed");
        let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();

        let edges = local_edges(&meta);
        let state_targets: BTreeSet<_> = edges
            .iter()
            .filter(|(from, _)| from == "arbitrate-state")
            .map(|(_, to)| to.as_str())
            .collect();
        assert_eq!(state_targets, BTreeSet::from(["arbitrate-core"]));

        let tools_targets: BTreeSet<_> = edges
            .iter()
            .filter(|(from, _)| from == "arbitrate-tools")
            .map(|(_, to)| to.as_str())
            .collect();
        assert_eq!(
            tools_targets,
            BTreeSet::from(["arbitrate-core", "arbitrate-state", "arbitrate-deepseek"])
        );

        let closures = resolved_external_closures(&meta);
        let hits = check_forbidden_external(
            &closures,
            &["arbitrate-core", "arbitrate-state"],
            FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS,
        );
        assert!(hits.is_empty(), "禁止的外部传递依赖 ({extra:?}): {hits:?}");
        assert!(
            !serde_json_has_preserve_order(&meta),
            "workspace 禁止启用 serde_json/preserve_order ({extra:?})"
        );
    }
}

#[test]
fn synthetic_forbidden_external_optional_dep_and_preserve_order_are_detected() {
    let clean_meta = serde_json::json!({
        "workspace_members": ["core-id", "state-id"],
        "packages": [
            {"id": "core-id", "name": "arbitrate-core", "manifest_path": "/w/core/Cargo.toml", "dependencies": []},
            {"id": "state-id", "name": "arbitrate-state", "manifest_path": "/w/state/Cargo.toml", "dependencies": []},
            {"id": "sj-id", "name": "serde_json", "manifest_path": "/ext/sj/Cargo.toml", "dependencies": []}
        ],
        "resolve": {
            "nodes": [
                {"id": "core-id", "features": [], "deps": [{"pkg": "sj-id"}]},
                {"id": "state-id", "features": [], "deps": [{"pkg": "core-id"}]},
                {"id": "sj-id", "features": ["std"], "deps": []}
            ]
        }
    });
    assert!(
        check_forbidden_external(
            &resolved_external_closures(&clean_meta),
            &["arbitrate-core", "arbitrate-state"],
            FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS,
        )
        .is_empty()
    );
    assert!(!serde_json_has_preserve_order(&clean_meta));

    // 反例：模拟通过非默认/可选 feature（`--all-features` 解析结果）在 state 引入间接 reqwest，并启用 preserve_order
    let meta = serde_json::json!({
        "workspace_members": ["core-id", "state-id"],
        "packages": [
            {"id": "core-id", "name": "arbitrate-core", "manifest_path": "/w/core/Cargo.toml", "dependencies": []},
            {"id": "state-id", "name": "arbitrate-state", "manifest_path": "/w/state/Cargo.toml",
             "dependencies": [{"name": "helper-crate", "optional": true}]},
            {"id": "mid-id", "name": "helper-crate", "manifest_path": "/ext/mid/Cargo.toml", "dependencies": []},
            {"id": "req-id", "name": "reqwest", "manifest_path": "/ext/req/Cargo.toml", "dependencies": []},
            {"id": "sj-id", "name": "serde_json", "manifest_path": "/ext/sj/Cargo.toml", "dependencies": []}
        ],
        "resolve": {
            "nodes": [
                {"id": "core-id", "features": [], "deps": [{"pkg": "sj-id"}]},
                {"id": "state-id", "features": ["opt-net"], "deps": [{"pkg": "core-id"}, {"pkg": "mid-id"}]},
                {"id": "mid-id", "features": [], "deps": [{"pkg": "req-id"}]},
                {"id": "req-id", "features": [], "deps": []},
                {"id": "sj-id", "features": ["std", "preserve_order"], "deps": []}
            ]
        }
    });
    let closures = resolved_external_closures(&meta);
    let hits = check_forbidden_external(
        &closures,
        &["arbitrate-core", "arbitrate-state"],
        FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS,
    );
    assert_eq!(hits, vec![(s("arbitrate-state"), s("reqwest"))]);
    assert!(serde_json_has_preserve_order(&meta));
}
```

- [x] **Step 3: 格式化并运行依赖图测试与工作区检查**

Run:
```sh
cargo fmt --all
cargo test --locked --test dependency_graph
cargo clippy --workspace --locked -- -D warnings
```
Expected: `dependency_graph` 共 8 项全部 PASS，全工作区严格 Clippy 0 warnings。

- [x] **Step 4: 提交 Task 4**

```sh
git add Cargo.toml Cargo.lock crates/arbitrate-state/Cargo.toml crates/arbitrate-tools/Cargo.toml tests/dependency_graph.rs
git commit -m "chore(deps): 锁定 M2 纯 Rust 依赖并扩展传递外部依赖黑名单门禁"
```

> 若本次因 `cargo deny` 同步更新了 `deny.toml`，一并 `git add deny.toml`。

---

### Task 5: Rust 测试底座与 `mcp-mock` 扩展

**Files:**
- Modify: `tests/support/mod.rs`
- Create: `tests/support_selftest.rs`
- Modify: `src/bin/mcp-mock.rs`
- Modify: `tests/mcp_mock_selftest.rs`

**Interfaces:**
- Consumes: `arbitrate_core::paths::canonical_project_root`（经 Task 4 根包 `[dev-dependencies]` 引入）、`tests/support/mod.rs` 既有 `TempRoot`/`CommandRunner`
- Produces:
  - `TempRoot::project_canonical(&self, name: &str) -> PathBuf`（直接委托 `arbitrate_core::paths::canonical_project_root`）
  - `TempRoot::seek_home_uncreated_env(&self) -> (String, String)`（仅返回 `("SEEK_HOME", <path>)` 而不预创建目录）与 `TempRoot::seek_sessions_dir_uncreated_env(&self) -> (String, String)`（仅返回 `("SEEK_SESSIONS_DIR", <path>)` 而不预创建目录），供 `--no-save` 初始不存在场景同时对 `$SEEK_HOME`、`SEEK_SESSIONS_DIR` 与 `<project>/.arbitrate` 断言 `snapshot_tree == None`；另提供 `TempRoot::seek_sessions_dir_env(&self) -> (String, String)`（与既有 `seek_home_env()` 一致预创建目录，供预置既有会话/配置测试使用）
  - `FsEntry`（`Dir` / `File(Vec<u8>)` / `Symlink(PathBuf)`）与 `snapshot_tree(root: &Path) -> Option<BTreeMap<PathBuf, FsEntry>>`（`None` 表示根目录不存在、`Some(map)` 表示根目录存在；显式区分「根目录缺失」与「新建空根目录」，捕获空目录、常规文件字节与符号链接，并对 `NotFound` 之外的任何目录枚举/元数据读取 I/O 错误直接 panic 失败）
  - `ScriptedRunner`（实现 `CommandRunner`，支持按序脚本输出队列、`call_count()`、`assert_zero_calls()`）
  - `src/bin/mcp-mock.rs` 支持可选 `match_tool` 字段（按 `params.name` 匹配 `tools/call`）、空行跳过与坏 JSON 返回 JSON-RPC `-32700` 而不 panic

- [x] **Step 1: 编写 `tests/support_selftest.rs` 与 `tests/mcp_mock_selftest.rs` 新增失败用例（RED）**

创建 `tests/support_selftest.rs`：

```rust
mod support;

use support::{CommandRunner, FsEntry, ScriptedRunner, StubOutput, TempRoot, snapshot_tree};

#[test]
fn temp_root_canonical_project_and_tree_snapshot_detect_any_mutation() {
    let root = TempRoot::new("support-snap");

    // 根目录缺失（None）与新建空根目录（Some({})）必须可区分
    let uncreated = root.path.join("not-yet-created");
    assert_eq!(snapshot_tree(&uncreated), None);
    std::fs::create_dir(&uncreated).unwrap();
    let created_empty = snapshot_tree(&uncreated);
    assert!(created_empty.as_ref().is_some_and(|m| m.is_empty()));
    assert_ne!(None, created_empty);

    let project = root.project_canonical("repo");
    let a = project.join("a.txt");
    std::fs::write(&a, b"before").unwrap();

    let before = snapshot_tree(&project).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before.values().next().unwrap(),
        &FsEntry::File(b"before".to_vec())
    );

    // 无改动时快照完全相等
    assert_eq!(Some(before.clone()), snapshot_tree(&project));

    // 修改文件内容被捕获
    std::fs::write(&a, b"after").unwrap();
    let after_edit = snapshot_tree(&project).unwrap();
    assert_ne!(before, after_edit);

    // 新建空子目录同样被捕获（防止 `--no-save` 或只读命令静默建空目录漏检）
    let empty_dir = project.join(".arbitrate");
    std::fs::create_dir_all(&empty_dir).unwrap();
    let after_empty_dir = snapshot_tree(&project).unwrap();
    assert_ne!(after_edit, after_empty_dir);
    assert_eq!(
        after_empty_dir.get(std::path::Path::new(".arbitrate")),
        Some(&FsEntry::Dir)
    );

    let (home_uncreated_key, home_uncreated_val) = root.seek_home_uncreated_env();
    assert_eq!(home_uncreated_key, "SEEK_HOME");
    assert_eq!(
        snapshot_tree(std::path::Path::new(&home_uncreated_val)),
        None
    );

    let (uncreated_key, uncreated_val) = root.seek_sessions_dir_uncreated_env();
    assert_eq!(uncreated_key, "SEEK_SESSIONS_DIR");
    assert_eq!(snapshot_tree(std::path::Path::new(&uncreated_val)), None);

    let (sessions_key, sessions_val) = root.seek_sessions_dir_env();
    assert_eq!(sessions_key, "SEEK_SESSIONS_DIR");
    assert!(
        snapshot_tree(std::path::Path::new(&sessions_val))
            .as_ref()
            .is_some_and(|m| m.is_empty())
    );
}

#[test]
fn scripted_runner_tracks_zero_calls_and_ordered_outputs() {
    let mut runner = ScriptedRunner::new(
        vec![
            StubOutput {
                status: 0,
                stdout: "first\n".into(),
                stderr: String::new(),
            },
            StubOutput {
                status: 2,
                stdout: String::new(),
                stderr: "denied\n".into(),
            },
        ],
        StubOutput {
            status: 1,
            stdout: String::new(),
            stderr: "exhausted".into(),
        },
    );
    runner.assert_zero_calls();

    let out1 = runner.run("git", &["status".into()], &[]);
    let out2 = runner.run("git", &["log".into()], &[]);
    let out3 = runner.run("git", &["diff".into()], &[]);
    assert_eq!(out1.status, 0);
    assert_eq!(out1.stdout, "first\n");
    assert_eq!(out2.status, 2);
    assert_eq!(out2.stderr, "denied\n");
    assert_eq!(out3.stderr, "exhausted");
    assert_eq!(runner.call_count(), 3);
    assert_eq!(runner.calls()[1].args, vec!["log"]);
}
```

在 `tests/mcp_mock_selftest.rs` 末尾追加 3 个用例：

```rust
#[test]
fn scripted_tools_call_dispatches_by_tool_name() {
    let script = serde_json::json!([
        {
            "match_method": "tools/call",
            "match_tool": "alpha",
            "respond": {"jsonrpc": "2.0", "result": {"content": [{"type": "text", "text": "from-alpha"}]}}
        },
        {
            "match_method": "tools/call",
            "match_tool": "beta",
            "respond": {"jsonrpc": "2.0", "result": {"content": [{"type": "text", "text": "from-beta"}]}}
        }
    ])
    .to_string();

    run_peer(&script, Duration::from_secs(5), |io| {
        io.send(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "beta", "arguments": {}}
        }))?;
        let first = io.recv()?;
        assert_eq!(first["id"], 10);
        assert_eq!(first["result"]["content"][0]["text"], "from-beta");

        io.send(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {"name": "alpha", "arguments": {}}
        }))?;
        let second = io.recv()?;
        assert_eq!(second["id"], 11);
        assert_eq!(second["result"]["content"][0]["text"], "from-alpha");
        Ok(())
    })
    .unwrap();
}

#[test]
fn reordered_tools_list_scripts_preserve_script_order() {
    let script_ab = serde_json::json!([{
        "match_method": "tools/list",
        "respond": {"jsonrpc": "2.0", "result": {"tools": [{"name": "alpha"}, {"name": "beta"}]}}
    }])
    .to_string();
    let script_ba = serde_json::json!([{
        "match_method": "tools/list",
        "respond": {"jsonrpc": "2.0", "result": {"tools": [{"name": "beta"}, {"name": "alpha"}]}}
    }])
    .to_string();

    for (script, expected) in [
        (script_ab, ["alpha", "beta"]),
        (script_ba, ["beta", "alpha"]),
    ] {
        run_peer(&script, Duration::from_secs(5), move |io| {
            io.send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))?;
            let resp = io.recv()?;
            let names: Vec<&str> = resp["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, expected);
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn malformed_json_returns_parse_error_and_keeps_peer_alive() {
    let script = serde_json::json!([{
        "match_method": "initialize",
        "respond": {"jsonrpc": "2.0", "result": {"ok": true}}
    }])
    .to_string();

    run_peer(&script, Duration::from_secs(5), |io| {
        writeln!(io.input, "{{not-valid-json").map_err(|e| e.to_string())?;
        let err = io.recv()?;
        assert!(err["id"].is_null());
        assert_eq!(err["error"]["code"], -32700);

        io.send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "initialize"}))?;
        let ok = io.recv()?;
        assert_eq!(ok["id"], 2);
        assert_eq!(ok["result"]["ok"], true);
        Ok(())
    })
    .unwrap();
}
```

- [x] **Step 2: 运行新增测试确认 RED 失败**

Run:
```sh
cargo test --locked --test support_selftest
cargo test --locked --test mcp_mock_selftest
```
Expected: `support_selftest` 编译失败（缺 `ScriptedRunner`/`snapshot_tree`），`mcp_mock_selftest` 的 `scripted_tools_call_dispatches_by_tool_name` 与 `malformed_json_returns_parse_error_and_keeps_peer_alive` 失败。

- [x] **Step 3: 扩展 `tests/support/mod.rs` 与 `src/bin/mcp-mock.rs`（GREEN）**

1. 在 `tests/support/mod.rs` 顶部补充导入 `use std::collections::{BTreeMap, VecDeque};` 与 `use std::path::Path;`，在 `TempRoot` 内新增：

```rust
    pub fn project_canonical(&self, name: &str) -> PathBuf {
        let p = self.project(name);
        arbitrate_core::paths::canonical_project_root(&p).unwrap()
    }

    /// 仅返回尚未创建的 `SEEK_HOME` 路径，不触碰磁盘；
    /// 供 `--no-save` 场景验证不会静默创建用户数据根及其子目录/缓存文件。
    pub fn seek_home_uncreated_env(&self) -> (String, String) {
        let p = self.path.join("user-uncreated");
        ("SEEK_HOME".into(), p.to_string_lossy().into_owned())
    }

    /// 仅返回尚未创建的 `SEEK_SESSIONS_DIR` override 路径，不触碰磁盘；
    /// 供 `--no-save` 场景验证不会静默创建会话目录。
    pub fn seek_sessions_dir_uncreated_env(&self) -> (String, String) {
        let p = self.path.join("sessions-override-uncreated");
        ("SEEK_SESSIONS_DIR".into(), p.to_string_lossy().into_owned())
    }

    /// 预创建已存在的 `SEEK_SESSIONS_DIR` override 目录并返回环境变量键值对；
    /// 供需要预置已有会话文件或持久化写入的测试使用。
    pub fn seek_sessions_dir_env(&self) -> (String, String) {
        let p = self.path.join("sessions-override");
        std::fs::create_dir_all(&p).unwrap();
        ("SEEK_SESSIONS_DIR".into(), p.to_string_lossy().into_owned())
    }
```

并在 `tests/support/mod.rs` 末尾追加 `FsEntry`、`snapshot_tree` 与 `ScriptedRunner`：

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEntry {
    Dir,
    File(Vec<u8>),
    Symlink(PathBuf),
}

/// 递归捕获根目录存在性及目录下全部空目录、常规文件原始字节与符号链接目标。
/// `None` 表示根目录不存在；`Some(map)` 表示根目录存在（空目录为 `Some({})`）。
/// 除根目录 `NotFound` 外，任何目录枚举、元数据或读文件错误均直接 panic 使测试失败。
pub fn snapshot_tree(root: &Path) -> Option<BTreeMap<PathBuf, FsEntry>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, FsEntry>) {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("snapshot_tree read_dir {}: {e}", dir.display()))
            .map(|entry| {
                entry
                    .unwrap_or_else(|e| panic!("snapshot_tree entry in {}: {e}", dir.display()))
                    .path()
            })
            .collect();
        paths.sort();
        for path in paths {
            let meta = std::fs::symlink_metadata(&path)
                .unwrap_or_else(|e| panic!("snapshot_tree metadata {}: {e}", path.display()));
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let ft = meta.file_type();
            if ft.is_symlink() {
                let target = std::fs::read_link(&path)
                    .unwrap_or_else(|e| panic!("snapshot_tree read_link {}: {e}", path.display()));
                out.insert(rel, FsEntry::Symlink(target));
            } else if ft.is_dir() {
                out.insert(rel, FsEntry::Dir);
                walk(base, &path, out);
            } else if ft.is_file() {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|e| panic!("snapshot_tree read {}: {e}", path.display()));
                out.insert(rel, FsEntry::File(bytes));
            } else {
                panic!("snapshot_tree unexpected file type at {}", path.display());
            }
        }
    }
    let meta = match std::fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("snapshot_tree root metadata {}: {e}", root.display()),
    };
    let mut out = BTreeMap::new();
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(root)
            .unwrap_or_else(|e| panic!("snapshot_tree read_link {}: {e}", root.display()));
        out.insert(PathBuf::from("."), FsEntry::Symlink(target));
    } else if ft.is_dir() {
        walk(root, root, &mut out);
    } else if ft.is_file() {
        let bytes = std::fs::read(root)
            .unwrap_or_else(|e| panic!("snapshot_tree read {}: {e}", root.display()));
        out.insert(PathBuf::from("."), FsEntry::File(bytes));
    } else {
        panic!("snapshot_tree unexpected root type at {}", root.display());
    }
    Some(out)
}

pub struct ScriptedRunner {
    calls: Vec<StubCall>,
    queue: VecDeque<StubOutput>,
    fallback: StubOutput,
}

impl ScriptedRunner {
    pub fn new(outputs: Vec<StubOutput>, fallback: StubOutput) -> Self {
        Self {
            calls: Vec::new(),
            queue: outputs.into(),
            fallback,
        }
    }

    pub fn calls(&self) -> &[StubCall] {
        &self.calls
    }

    pub fn call_count(&self) -> usize {
        self.calls.len()
    }

    pub fn assert_zero_calls(&self) {
        assert!(
            self.calls.is_empty(),
            "expected zero command invocations, got {:?}",
            self.calls
        );
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(&mut self, program: &str, args: &[String], env: &[(String, String)]) -> StubOutput {
        self.calls.push(StubCall {
            program: program.into(),
            args: args.to_vec(),
            env: env.to_vec(),
        });
        self.queue
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone())
    }
}
```

2. 更新 `src/bin/mcp-mock.rs`：

```rust
// 测试辅助 bin：脚本驱动 MCP stdio 对端；产品构建/安装必须 --bin arbitrate。
use std::io::{BufRead, Write};

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: mcp-mock <script.json>");
    let script: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                let err = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": serde_json::Value::Null,
                    "error": {"code": -32700, "message": "Parse error"}
                });
                if writeln!(stdout, "{err}").is_err() || stdout.flush().is_err() {
                    break;
                }
                continue;
            }
        };
        let Some(id) = req.get("id") else { continue }; // notification 不回包。
        let method = req["method"].as_str().unwrap_or("");
        let tool_name = req
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str());
        let resp = if let Some(entry) = script.iter().find(|e| {
            e["match_method"].as_str() == Some(method)
                && match e.get("match_tool").and_then(|t| t.as_str()) {
                    Some(expected) => tool_name == Some(expected),
                    None => true,
                }
        }) {
            if entry["stall"].as_bool() == Some(true) {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            }
            let mut resp = entry.get("respond").expect("脚本条目缺 respond").clone();
            assert!(resp.is_object(), "respond 必须为 JSON 对象");
            resp["id"] = id.clone();
            resp
        } else {
            serde_json::json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601, "message":"Method not found"}})
        };
        if writeln!(stdout, "{resp}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}
```

- [x] **Step 4: 格式化并运行自测确认 GREEN**

Run:
```sh
cargo fmt --all
cargo test --locked --test support_selftest --test mcp_mock_selftest
cargo clippy --workspace --locked -- -D warnings
```
Expected: `support_selftest`（2 项）与 `mcp_mock_selftest`（6 项）全部 PASS，Clippy 0 warnings。

- [x] **Step 5: 提交 Task 5**

```sh
git add tests/support/mod.rs tests/support_selftest.rs src/bin/mcp-mock.rs tests/mcp_mock_selftest.rs
git commit -m "test(support): 扩展目录快照、脚本化命令替身与 mcp-mock 按工具名分发"
```

---

### Task 6: M2 持久化 Schema 规范、测试矩阵、三平台 CI 与 M2.0 归档签收

**Files:**
- Create: `docs/m2-state-schema.md`
- Create: `docs/m2-test-matrix.md`
- Add（仅在冻结实现 SHA 的三平台原生 CI 通过后）: `docs/superpowers/plans/2026-12-03-m2-plan1-foundation-contracts.md`
- Create（仅在三平台原生 CI 通过后）: `docs/archive/m2-foundation-contracts/README.md`
- Create（仅在三平台原生 CI 通过后）: `docs/archive/m2-foundation-contracts/2026-12-03-m2-plan1-foundation-contracts.md`

**Interfaces:**
- Consumes: Task 1–5 全部实现提交、`plans/m2-headless-agent.md`（r3）、`docs/m2-scenarios.md`、`tests/event_fixtures.rs`、`docs/cli-source-audit.md`
- Produces: M2.1–M2.5 共同遵循的单一事实源磁盘 Schema 规范与测试矩阵，以及经三平台原生 CI 验证的 M2.0 签收归档

- [x] **Step 1: 编写 `docs/m2-state-schema.md`（具体字段、类型、锁协议与禁写矩阵，零占位）**

创建 `docs/m2-state-schema.md`，必须逐字固化以下精确字段与协议表（供 M2.1–M2.4 直接编码，不留自由发挥空间）：

1. **通用持久化不变量**：
   - 数据根：`SEEK_HOME`（非空原样）> `<OS home>/.arbitrate`；项目目录：`<canonical_cwd>/.arbitrate`；无 `~/.seek`/`.seek` 回退。
   - 时间字段统一使用 **Unix epoch 秒（`i64`，UTC）**（延续 M0 `pricing`/`types`/`opencatalog` 约定；导出 Markdown 或 CLI 展示时用纯 `std` 格式化为 RFC 3339）。
   - 权限与原子写：目录 `0700`、敏感文件 `0600`（Unix）；原子写采用同目录排他临时文件 `<filename>.<pid>.<counter>.tmp`（`create_new(true)`）→ `write_all` → `sync_all` → `rename`（Windows 共享冲突 `PermissionDenied` / `os error 32` 有界重试，失败清理 tmp）。
   - 版本策略：全部 JSON/JSONL 格式独立从 `schema_version: u32 = 1` 起步；缺省或非 `1` 一律按未知版本明确报错（除 `soul.md` 与 `.arbitrate/project-id` 单独定义如下）。**注**：Session JSONL 的 `schema_version` **仅存在于 Line 1 Header**，Lines 2..N 消息行继承首行版本而不重复携带 `schema_version`；其余按行独立 schema 的 JSONL（`memory.jsonl`、`archived.jsonl`、`checkpoints.jsonl`、`checkpoints/index.jsonl`、`.stats.jsonl`、`hooks-audit.jsonl`）每行各自携带 `schema_version: 1`。

2. **Session JSONL（`schema_version = 1`）与单写者提交边界**：
   - 路径优先级：`SEEK_SESSIONS_DIR` > `<root>/sessions`；文件名 `<id>.jsonl`，独立稳定锁文件 `<id>.lock`；ID 格式 `YYYYMMDD-HHMMSS-<16 lowercase hex>`（8 字节 CSPRNG，拒空串、`.`、`..`、`/`、`\`）。
   - **Line 1 Header JSON 精确字段表**：

| 字段 | 类型 | 必填 / 默认 | 语义 |
|---|---|---|---|
| `schema_version` | `u32` | 必填，恒为 `1` | 未知值 hard error |
| `id` | `String` | 必填，与文件名匹配 | 会话 ID |
| `created_at` | `i64` | 必填 | Unix 秒 |
| `updated_at` | `i64` | 必填 | 最近一次原子提交 Unix 秒 |
| `model` | `String` | 默认 `""` | 最近生效模型 ID |
| `yolo` | `bool` | 默认 `false` | 会话保存的 yolo 标记 |
| `plan` | `bool` | 默认 `false` | 会话保存的 plan 标记 |
| `goal` | `String` | 默认 `""` | 目标摘要 |
| `cwd` | `String` | 默认 `""` | 规范化物理工作目录 |
| `system_prompt` | `String` | 默认 `""` | 启动冻结的 system prompt |
| `turns` | `u64` | 默认 `0` | 已提交轮次 |
| `tool_calls` | `u64` | 默认 `0` | 已提交工具调用总数 |
| `usage` | `Usage` | 默认全 0 | `arbitrate_core::types::Usage` 累计值 |
| `cumulative_cost_usd` | `f64` | 默认 `0.0` | 锁定累计成本（含平价调用，经 `Tracker::set_base_locked` 恢复） |
| `committed_message_count` | `usize` | 必填，初始 `0` | 已提交消息前缀条数（`Lines 2..(2 + committed_message_count)`） |
| `parent_id` | `String` | 默认 `""` | `fork()` 来源会话 ID |
| `effort` | `String` | 默认 `""` | 最近生效 effort |
| `tools` | `Vec<String>` | 默认 `[]` | 启动冻结工具名有序列表（`-resume` 变更告警用） |

   - **Lines 2..N Message DTO 精确字段表（不携带 `schema_version`，仅首行 Header 含 `schema_version: 1`）**：

| 字段 | 类型 | 必填 / 默认与序列化规则 | 语义 |
|---|---|---|---|
| `role` | `String` | 必填，非空 | 消息角色（`user`/`assistant`/`tool`/`system` 等） |
| `content` | `String` | 默认 `""`，空串可省略（`skip_serializing_if = "String::is_empty"`） | 文本内容 |
| `name` | `String` | 默认 `""`，省略空串 | 工具名/参与者名 |
| `tool_call_id` | `String` | 默认 `""`，省略空串 | `tool` 角色对应的调用 ID |
| `tool_calls` | `Vec<DiskToolCall>` | 默认 `[]`，省略空数组 | assistant 发出的工具调用列表 |
| `images` | `Vec<DiskImageRef>` | 默认 `[]`，省略空数组 | 图片资产引用列表 |
| `files` | `Vec<DiskFileRef>` | 默认 `[]`，省略空数组 | 文件资产/Files API 引用列表 |
| `reasoning_content` | `String` | 默认 `""`，省略空串 | 推理内容 |
| `predicted_next` | `String` | 默认 `""`，省略空串 | `AgentEnd` 后预测的下一步建议 |

   - **消息嵌套 DTO 精确字段表（与 `arbitrate_core::types::{ToolCall, ImagePart, FilePart}` 对齐）**：

| DTO | 字段 | 类型 | 必填 / 默认与序列化规则 | 语义 |
|---|---|---|---|---|
| `DiskToolCall` | `id` | `String` | 必填，非空 | 工具调用 ID（**不落盘**流式 `index`，恢复时置 `None`） |
| `DiskToolCall` | `kind` | `String` | 默认 `""`，省略空串（典型值 `"function"`） | 调用类型 |
| `DiskToolCall` | `name` | `String` | 必填，非空 | 工具名 |
| `DiskToolCall` | `arguments` | `String` | 默认 `""`，省略空串 | 原始 JSON 参数文本 |
| `DiskImageRef` | `asset` | `String` | 必填，非空 | 本地图片资产相对引用（**不落盘** `url`/base64 data URL） |
| `DiskFileRef` | `asset` | `String` | 默认 `""`，省略空串 | 本地文档资产相对引用（纯远端 `file_id` 时可空） |
| `DiskFileRef` | `file_id` | `String` | 默认 `""`，省略空串 | 远端 Files API 返回的文件 ID |
| `DiskFileRef` | `expires_at` | `i64` | 默认 `0`，`0` 时省略（`0` 表示永不过期或未知） | 远端 `file_id` 过期 Unix 秒 |
| `DiskFileRef` | `purpose` | `String` | 默认 `""`，省略空串 | 远端上传用途 |

   - **单写者生命周期独占锁、数据文件句柄生命周期与写入原语**：
     - 持久化会话通过写者句柄（`SessionWriter`）在 **`create()` 或 `open_for_resume()` 时获取独立稳定锁文件 `<sessions-dir>/<id>.lock`（Rust 1.90 `std::fs::File::try_lock()`），并持续持锁覆盖整个写者生命周期**（跨越所有 `append_message` → `TurnEnd` `save_atomic` → `AgentEnd` `predicted_next` `save_atomic` 直至句柄 drop/进程退出）；绝不按单次方法调用临时加解锁，防止两进程在追加与提交之间交替成为写者。
     - 第二写者在持锁期间调用 `create` / `open_for_resume` 立即返回 `SessionError::Locked`；句柄释放或进程异常退出时由 OS 自动释放锁，**且保留稳定 `<id>.lock` 文件不删除**（避免 unlink 造成新旧 inode 锁分裂竞争）。M2.1 批 A 须使用两进程测试验证「进程 A 在 `append_message` 与 `TurnEnd` `save_atomic` 之间持锁期间，进程 B 尝试续作被 `SessionError::Locked` 拒绝」。
     - **数据文件句柄生命周期（防止 `rename` 后写旧 inode 静默丢消息）**：`<id>.lock` 句柄在 `SessionWriter` 生命周期内保持打开不动，但 `<id>.jsonl` 会在 `save_atomic` 时经 `tmp + sync_all + rename` 替换为新 inode（且 Windows 上未关闭的自身写句柄会阻挡 `rename`）。因此 `SessionWriter` **严禁**跨 `save_atomic` 复用旧的 `<id>.jsonl` 句柄，必须二选一：
       1. **按次重开（推荐）**：不常驻 `<id>.jsonl` 句柄，每次 `append_message` 按当前路径 `<sessions-dir>/<id>.jsonl` 以 `OpenOptions::new().create(false).append(true)` 重新打开、写入单行 JSON + `\n` + `flush()` 后立即关闭；
       2. **原子替换后重绑**：若缓存数据句柄，则在 `save_atomic` 执行 `rename` 前先关闭旧句柄，并在 `rename` 成功后立即按当前路径以 `append` 模式重新绑定到新文件。
       M2.1 批 A 必须包含多轮端到端测试，验证「**Turn 1 `append_message` → `save_atomic` → Turn 2 `append_message` → 无锁 `read_messages_page` 立即可见 Turn 2 消息 → Turn 2 `save_atomic` → 释放句柄后重启 `load`/`open_for_resume` 完整恢复两轮消息**」。
     - `append_message`：在已持锁的 `SessionWriter` 上向当前路径 `<id>.jsonl` 追加 1 条单行 JSON + `\n` + `flush()`，不改首行 `committed_message_count`。
     - `save_atomic`：在 `TurnEnd`（更新 `committed_message_count`、`turns`、`tool_calls`、`usage`、`cumulative_cost_usd`、`updated_at`）与 `AgentEnd` 后写入非空 `predicted_next` 时，原子重写 `<id>.jsonl`。
   - **四类读取/恢复行为矩阵**：

| 入口 | 持锁与生命周期 | 非法首行 / 未知版本 / `committed_message_count` 越界 | 已提交前缀（`0..committed_message_count`）坏行 | 未提交尾段（完整 JSON 行） | 未提交尾段（EOF 截断半行 / 坏行） |
|---|---|---|---|---|---|
| `load`（严格只读，供 `session export`/完整性检查） | 否 | 报错 | 报错 | 明确告警，仅返回已提交前缀 | 报错（不静默置空） |
| `load_committed_prefix_readonly`（无盘续作，供 `--no-save -resume`/`-continue`） | 否（零写入、不清理尾段） | 报错 | 报错 | 明确告警，仅返回已提交前缀 | 明确告警，越过未提交残尾并仅返回已提交前缀（不触碰磁盘） |
| `open_for_resume`（持久化续作） | 是（获取 `<id>.lock` 并持续持有至写者退出） | 报错 | 报错 | 告警并原子截断重写至已提交前缀 | 告警并原子截断重写至已提交前缀 |
| `read_messages_page`（无锁分页） | 否 | 报错 | 报错 | 正常返回进行中完整记录 | 仅跳过 EOF 无换行未完行；完整坏行报错 |

3. **Memory（`schema_version = 1`）与 Soul（`soul.md`）**：
   - `manifest.json`：`{ schema_version: 1, project_id: String, abs_path: String, created_at: i64, updated_at: i64 }`。
   - `memory.jsonl` / `archived.jsonl`（单行硬上限 `4 MiB`）：每行 `{ schema_version: 1, name: String, tagline: String, content: String, tags: Vec<String>, pinned: bool, auto_sourced: bool, observe_count: u64, recall_count: u64, created_at: i64, updated_at: i64, last_recalled_at: i64, stale_since: Option<i64>, archived_at: Option<i64>, archive_reason: Option<String> }`；非法 JSON 或未知版本明确报错。
   - `observe-stats.json`：`{ schema_version: 1, sessions_observed: u64, candidates_seen: u64, candidates_saved: u64, updated_at: i64 }`。
   - `soul.md`：YAML frontmatter 含 `schema_version: 1`，正文保留 `## Stable` / `## Pending` 及用户自定义其他段落；未知 `schema_version` 报错。

4. **Checkpoint（`schema_version = 1`）**：
   - 固定存储目录：`Paths::session_checkpoint_dir(canonical_cwd, sid)`（`<root>/projects/<pid>/sessions/<sid>/`）。
   - `checkpoints.jsonl`（Git 层）：每行 `{ schema_version: 1, turn: u64, ref_name: String, commit_sha: String, kind: ChangeKind, label: String, created_at: i64 }`。
   - `checkpoints/index.jsonl`（File CAS 层）：每行 `{ schema_version: 1, seq: u64, path: String, before_sha: String, after_sha: String, binary: bool, created_at: i64 }`（`ZeroSHA = "0"` 表示文件不存在；blob 路径 `checkpoints/blobs/sha256/<aa>/<bb>/<rest>`）。

5. **Skill（`schema_version = 1`）**：
   - `.install.json`：`{ schema_version: 1, name: String, source_type: "local"|"git"|"https", source: String, subpath: Option<String>, resolved_commit: Option<String>, sha256: Option<String>, installed_at: i64, updated_at: i64 }`（`--project` 安装不写 `.install.json`；`skill_fetch` 暂存使用会话私有 `stage_id` 与内容摘要核验，不暴露裸暂存路径给外部契约）。
   - `.stats.jsonl`：每行 `{ schema_version: 1, ts: i64, skill: String, session_id: String, project_id: String, model: String, provider: String, stage: String, verdict: String }`（读取跳过空行、容忍坏行并计入损坏计数）。

6. **Hooks 与 MCP 项目信任库（`schema_version = 1`）**：
   - `trusted-projects.json`：`{ schema_version: 1, entries: BTreeMap<String, TrustRecord> }`，键为资源域前缀 + 规范化项目路径（`"hooks:<canonical_project_path>"` 与 `"mcp:<canonical_project_path>"`），值 `{ scope: "hooks"|"mcp", project_path: String, sha256: String, approved_at: i64 }`；**单缓冲区不变量**：一次读取配置文件全部字节至内存，同一缓冲区计算 SHA-256 并交由解析器消费，禁止校验后重读磁盘；文件损坏降级为空集合并告警（绝不隐式信任）。
   - `hooks-audit.jsonl`：每行 `{ schema_version: 1, ts: i64, session_id: String, event: String, hook: String, tool: String, exit_code: i32, denied: bool, duration_ms: u64, reason: String, injected_bytes: Option<usize> }`。

7. **跨域项目身份与项目移动矩阵**：
   - `.arbitrate/project-id`：独立纯文本 v1 标记，精确格式为 `16 位小写 hex + "\n"`（仅兼容 Rust 创建）。
   - 移动行为：`memory` 优先读取 `<canonical_cwd>/.arbitrate/project-id` 并在移动后更新 `manifest.json.abs_path`（记忆随目录移动）；`assets`/`plans`/`checkpoints`/`subagents_index` 与 `hooks`/`mcp` 信任记录均锚定 `core::paths::project_id(canonical_cwd)`（移动后进入新路径命名空间并强制重新信任；全局 `sessions/` 仍可 `-resume`，原路径缺失资产由 `ResolveImages`/`ResolveFiles` never-error 降级）。

8. **Plan Markdown 快照（`<root>/projects/<pid>/plans/<slug>.md`）**：
   - 头部包含 `schema_version: 1`、`session_id`、`created_at` 与 `source: "propose"`；仅作可读归档，状态恢复以已提交 transcript 为唯一权威。

9. **`--no-save` 自动写入禁令矩阵与 M2.4/M2.5 Linux musl CI 升级计划**：

| 持久化目标 | `--no-save` 行为 | 允许的只读 / 内存操作 |
|---|---|---|
| `sessions/` 与 `SEEK_SESSIONS_DIR` | 禁止创建/追加/重写任何 `.jsonl` 或 `.lock` | 内存生成稳定会话 ID（供 OpenCode `x-opencode-session`）；`-resume`/`-continue` 走 `load_committed_prefix_readonly`（告警并越过未提交残尾，零磁盘写入） |
| `memory`（`manifest.json`/`memory.jsonl`/`.arbitrate/project-id`/`observe-stats.json`） | 禁止注册 `memory_*` 工具、禁止 GC 与统计写盘 | 允许只读 `LoadReadOnly` 构建提示 |
| `plans/` 快照、`skillstats`、无会话 `checkpoint` | 禁止写盘 | — |
| `<project-dir>/assets/` | 禁止落盘图片/文档资产 | 附件走内存态或行内降解注记 |
| `trusted-projects.json` & `hooks-audit.jsonl` | 禁止写盘（不弹窗授权、不追加审计） | 只读查询既有授权 |
| `opencode-catalog.json` | `Catalogue::refresh` 传 `cache_path = None` | 仅在内存中发布新快照 |
| 显式获批工具（如 `-yolo` 下 `write`/`edit`/`bash`）与已信任 hook 自身外部副作用 | 按各自权限/信任契约独立处理，不属产品自动持久化 | — |

   - **Linux musl CI 演进**：M2.0–M2.3 保持 `.github/workflows/ci.yml` 的 `cargo check --workspace --locked --target x86_64-unknown-linux-musl`；M2.4/M2.5 交付首个可用 `arbitrate` CLI 时升级为 `cargo build --bin arbitrate --locked --target x86_64-unknown-linux-musl`，并校验 ELF 无 `PT_INTERP`、动态段无 `DT_NEEDED`，且执行 musl 产物 `-version` 冒烟。

- [x] **Step 2: 编写 `docs/m2-test-matrix.md`（完整映射表）**

创建 `docs/m2-test-matrix.md`，包含以下三张完整映射表：

1. **`docs/m2-scenarios.md` 12 条场景映射表**：逐条列出 `#1`–`#12` 对应的目标批次（M2.1 / M2.2 / M2.3 / M2.4 / M2.5）、责任 crate、测试文件名与核心断言，其中重点固化：
   - `#1`：单写者全生命周期锁（两进程争用）、`save_atomic` 后继续 `append_message` 并立即可分页可见与重启恢复、以及 `open_for_resume` 清理未提交尾段；
   - `#2`（`--no-save` 无盘验收，批 A 单元 + 批 D / M2.5 端到端）：按 M2 总纲禁写矩阵，必须**同时对三处持久化目标做 `snapshot_tree` 前后对照**——**`$SEEK_HOME`**（覆盖 `projects/<pid>/assets/`、`plans/`、`checkpoints/`、`memory/`、`trusted-projects.json`、`hooks-audit.jsonl`、`opencode-catalog.json`、`skillstats` 与默认 `sessions/`）、**`SEEK_SESSIONS_DIR`**、以及**项目元数据目录 `<canonical_project>/.arbitrate`**（覆盖 `.arbitrate/project-id` 等项目标记）；批 D / M2.5 端到端测试须构造**包含图片/文档附件引用输入，并同时启用 hooks、MCP 与 OpenCode 目录刷新**的 Rust 替身，且显式覆盖两类基线：
     - **(a) 初始不存在基线**：经 `TempRoot::seek_home_uncreated_env()` 与 `TempRoot::seek_sessions_dir_uncreated_env()` 注入（且项目下无 `.arbitrate` 目录），断言运行前后三处 `snapshot_tree` 均为 `None`（杜绝静默创建任何空目录、项目标记、附件或 `opencode-catalog.json`）；
     - **(b) 既有数据基线**：经 `TempRoot::seek_home_env()`、`TempRoot::seek_sessions_dir_env()` 与预置 `<canonical_project>/.arbitrate`（含已有会话 `.jsonl`、`--no-save -resume` 未提交残尾、既有项目 hooks/MCP 配置与已有 `opencode-catalog.json`/记忆数据），断言运行前后三处 `snapshot_tree` 的目录树、空目录与所有文件原始字节保持完全一致；
   - `#10`：`mcptool` `NoPrefix` 保留 M4 四名与 `mcp-mock` 乱序测试。
2. **15 类内部事件（`tests/event_fixtures.rs`）全量覆盖映射表**：
   - 既有 4 份 M0 fixture（`plain-text.jsonl`、`tool-call.jsonl`、`permission-denied.jsonl`、`plan.jsonl`）实际覆盖 **11 类**事件：`AgentStart`、`AgentEnd`、`TurnStart`、`TurnEnd`、`MessageStart`、`MessageDelta`、`MessageEnd`、`ToolExecStart`、`ToolExecEnd`、`PlanProposalApproved`、`PlanStepUpdated`。
   - **缺失的 4 类事件须在批 C（`arbitrate-agent`）显式指定补充测试，并断言合并覆盖集合严格等于 `tests/event_fixtures.rs` 全部 15 类 `KINDS`**：
     - `ToolDelta`：驱动实现 `StreamingTool` 的 `think` 工具，断言在 `ToolExecStart` 与 `ToolExecEnd` 之间发射增量 `ToolDelta` 事件。
     - `ErrorEvent`：驱动流中断、未确认孤儿 `tool_calls` 或 `finish_reason == "length"` 截断场景，断言发射 `ErrorEvent`（且孤儿 `tool_calls` 不提交历史）。
     - `PlanProposalAdjustRequested`：注入 `AskUserCallback` 返回 `adjust`（附调整意见），断言发射 `PlanProposalAdjustRequested` 且保持 `PlanAnalyze`。
     - `PlanProposalCancelled`：注入 `AskUserCallback` 返回 `cancel`，断言发射 `PlanProposalCancelled`、清空计划审批状态并退出 `PlanAnalyze`。
3. **10 类 CLI 公开 NDJSON 投影映射表**：`agent_start`、`turn_start`、`text_delta`、`reasoning_delta`、`tool_start`、`tool_delta`、`tool_end`、`turn_end`、`agent_end`、`error` → 批 D & M2.5（`arbitrate -p -json`），明确逐条内部事件投影规则（`MessageDelta{delta, reasoning}` 拆分为 `text_delta`/`reasoning_delta`；`PlanProposal*`/`PlanStepUpdated`/`MessageStart`/`MessageEnd` 不作为独立 CLI stdout 行发射；错误发射 `error` 并返回非零退出码；诊断仅输出到 stderr）。

- [x] **Step 3: 执行本地全量验收门禁（确认全绿后再冻结提交）**

Run:
```sh
git diff --exit-code main -- assets/webfrontend.html assets/LICENSE assets/NOTICE
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-core --lib --test paths --locked -- -D warnings
cargo clippy -p arbitrate-deepseek -p arbitrate-llm -p arbitrate-state -p arbitrate-tools --all-targets --locked -- -D warnings
cargo clippy --test dependency_graph --test support_selftest --test mcp_mock_selftest --locked -- -D warnings
cargo build --workspace --locked
cargo test --workspace --locked
```

Expected:
- 冻结资产零差异。
- `fmt`、全工作区严格 `clippy`、受影响 crate/测试严格 `clippy`、`cargo build --workspace --locked` 全绿。
- `cargo test --workspace --locked` 全部离线测试通过、0 failed（既有 488 项 + 本批新增测试全部通过，原有 5 个 ignored 维持不变）。

- [x] **Step 4: 提交规范文档（冻结实现 SHA）**

```sh
git add docs/m2-state-schema.md docs/m2-test-matrix.md
git commit -m "docs(m2): 定稿 M2 持久化 Schema、单写者提交边界与测试矩阵"
```

- [x] **Step 5: 推送功能分支并等待冻结实现 SHA 的三平台原生 CI 全绿**

```sh
git push -u origin feat/m2-foundation-contracts
```

记录冻结实现提交 `IMPLEMENTATION_SHA=$(git rev-parse HEAD)`，随后用 `gh` 查询对应 SHA 的三平台原生 CI（Linux 含 `cargo-deny` 与 `musl check`、macOS、Windows 含原生构建）：

```sh
gh run list --repo bluetoblack9/JueHArbitrate --branch feat/m2-foundation-contracts --limit 5 --json databaseId,headSha,event,status,conclusion,url
```

待 `headSha == IMPLEMENTATION_SHA` 的 run 全部 `completed / success` 后，设置该 run 的 `RUN_ID` 并核对三平台 job 链接：

```sh
# 执行前替换为上一步返回的实际 databaseId：
# RUN_ID=1234567890
: "${RUN_ID:?must set RUN_ID}"
gh run view "$RUN_ID" --repo bluetoblack9/JueHArbitrate --json jobs --jq '.jobs[] | {name, status, conclusion, url}'
```

- [x] **Step 6: 冻结实现 SHA 的三平台原生 CI 全绿后提交推送计划原件与 M2.0 验收归档**

1. 在计划原件 `docs/superpowers/plans/2026-12-03-m2-plan1-foundation-contracts.md` 中按实际验收结果更新已完成步骤的勾选状态，再复制原件到 `docs/archive/m2-foundation-contracts/2026-12-03-m2-plan1-foundation-contracts.md`。
2. 编写 `docs/archive/m2-foundation-contracts/README.md`，逐项写明基线 SHA、冻结实现 SHA（含 Task 1–6 各提交）、本机平台与测试计数、Linux/macOS/Windows 三平台原生 CI Job 链接与 `cargo-deny` / `musl check` 结果，以及 `PR 待创建` 占位（合并后可按既定流程补记）。
3. 将计划原件、归档快照与验收 README 纳入同一个提交并推送：

```sh
git add docs/superpowers/plans/2026-12-03-m2-plan1-foundation-contracts.md docs/archive/m2-foundation-contracts/2026-12-03-m2-plan1-foundation-contracts.md docs/archive/m2-foundation-contracts/README.md
git commit -m "docs(m2): 归档 M2.0 前置契约与三平台 CI 验收记录"
git push
```

- [ ] **Step 7: 创建 PR、合并、校验祖先并清理本地分支**

1. 在 GitHub 创建目标为 `main` 的 PR（`gh pr create --repo bluetoblack9/JueHArbitrate --base main --head feat/m2-foundation-contracts ...`），待 PR CI 与评审通过后以 **merge commit** 合并。
2. 合并后，先显式设置已记录的 `IMPLEMENTATION_SHA` 与 `ARCHIVE_SHA`（归档提交 SHA），执行带双祖先门禁的同步与删分支命令：

```sh
set -e
# 执行前替换为实际记录的完整提交 SHA：
# IMPLEMENTATION_SHA=<frozen-impl-sha>
# ARCHIVE_SHA=<archive-commit-sha>
: "${IMPLEMENTATION_SHA:?must set IMPLEMENTATION_SHA}"
: "${ARCHIVE_SHA:?must set ARCHIVE_SHA}"
git switch main
git pull --ff-only origin main
git merge-base --is-ancestor "$IMPLEMENTATION_SHA" HEAD
git merge-base --is-ancestor "$ARCHIVE_SHA" HEAD
git branch -d feat/m2-foundation-contracts
git status --short --branch
```

Expected: 两个祖先检查均返回 0，`feat/m2-foundation-contracts` 成功删除，本地 `main` 处于干净状态，M2.1（批 A）解除阻塞。
