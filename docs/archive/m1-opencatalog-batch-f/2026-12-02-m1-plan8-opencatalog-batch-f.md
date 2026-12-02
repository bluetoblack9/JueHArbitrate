# M1.3 批 F OpenCode 模型目录实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**目标**　交付 OpenCode Go 订阅 lane 的模型目录库，用内置价卡与窗口播种，支持带凭据刷新、原子磁盘缓存和整体替换运行时覆盖。

**架构**　`arbitrate-llm::opencatalog` 持有目录模型、wire 转换、单次 HTTP 抓取、缓存和进程级发布。core 继续持有内置价卡、窗口和运行时覆盖表，目录通过已有 setter 发布。刷新先取得有效快照，再发布内存，最后尝试写缓存。

**技术栈**　Rust 1.90.0、edition 2024、现有 reqwest/rustls、Tokio、Serde、serde_json 与标准库。

## 全局约束

- 计划基线为 `00fd800be0cab496485039caa4b1ae09b5cb0f0f`（PR #7 合并提交）。功能分支为 `feat/m1-opencatalog-batch-f`。规格见工作区父级 `plans/m1-providers.md` 的 M1.3、M1.4、§3 和 §4，签收边界见 [M1 Provider 契约](../../m1-provider-contract.md)。
- 静态参考为 `cb27b90d2979f5f840526100b28ade586d034df9` 的 `internal/opencatalog/opencatalog.go`。测试须用 Rust、自有 fixture、回环 HTTP 和合成 Bearer 值。缓存采用 Rust 自有快照格式，用户根由 `arbitrate_core::paths` 解析。[上游锁定参照](../../../UPSTREAM-REFERENCE.txt)
- 继续使用现有依赖与特性。Cargo 清单、Cargo.lock 和冻结资产保持字节一致。llm 和 deepseek 分别只依赖本地 core。core 仅增加内置表的只读查询。
- 默认 GET `https://opencode.ai/inference/go/v1/models`，Bearer 凭据必填，默认超时 5 秒。成功响应上限 1 MiB。非 2xx 保留状态和最多 512 UTF-8 字节的脱敏前缀。共享传输禁重试与自动重定向，目录请求继承产品 User-Agent。
- 目录仅为菜单、预估价格和上下文预算提供数据。M2/M3 负责读取禁用开关、启动时加载可用快照、排程后台刷新、接入 `/model refresh` 与 UI。真实 OpenCode 计费资格与 DeepSeek 真实端点冒烟归 M1.4，离线验证无需真实凭据。
- 一等 lane 保护集为 `deepseek-flash`、`deepseek-v4-pro`、`glm-5.3`，仅过滤覆盖表。保留来自目录的菜单行。空快照跳过发布，非空快照归并出的两个覆盖表各自整体替换，过滤所得空表也执行 setter。
- 先执行 Task 1。Task 2 和 Task 4 可独立实施，Task 3 依赖 Task 2，Task 5 依赖 Task 3 和 Task 4。主模型复核接口、串行处理 `src/opencatalog.rs` 的模块注册与导出、运行验收。以下命令从仓库根执行，代码路径相对于仓库根。

## 执行前核对

本地继续使用已创建的功能分支。全新 checkout 执行 `git switch main`、`git pull --ff-only origin main`，再执行 `git switch -c feat/m1-opencatalog-batch-f`。若远端 main 已前进，核对 core 费率/窗口、llm 传输、共享 fixture 和 CI 差异后记录实际基线，同步更新 Task 6 的比较基线。Rust 单仓 checkout 可按本计划中的请求、状态契约和验收用例执行。

```sh
git status --short --branch
git branch --show-current
git merge-base --is-ancestor 00fd800be0cab496485039caa4b1ae09b5cb0f0f HEAD
```

## 文件分工

| Task | 实现 | 验证 |
| --- | --- | --- |
| 1　内置基线和时间窗口 | `crates/arbitrate-core/src/pricing.rs`、`crates/arbitrate-core/src/budget.rs`、`crates/arbitrate-llm/src/lib.rs`、`crates/arbitrate-llm/src/opencatalog.rs` | `crates/arbitrate-llm/tests/opencatalog_baseline.rs`，core 的 pricing、budget、cache |
| 2　解析与标签 | `crates/arbitrate-llm/src/opencatalog/wire.rs` 与模块导出 | 合成目录 envelope、归并顺序、倍率、Unicode 标签 |
| 3　单次 HTTP 抓取 | `crates/arbitrate-llm/src/opencatalog/fetch.rs` 与模块导出 | 回环鉴权、大小边界、错误、超时 |
| 4　磁盘与开关 | `crates/arbitrate-llm/src/opencatalog/cache.rs` 与模块导出 | 临时用户根、原子替换、缓存损坏、禁用值 |
| 5　目录发布与刷新 | `crates/arbitrate-llm/src/opencatalog/catalogue.rs` 与模块导出 | 独立进程的生命周期测试，覆盖菜单、费率、窗口和缓存 |
| 6　签收与归档 | 本计划、`docs/m1-provider-contract.md`、归档快照 | 本机工作区门禁、实现提交原生 CI、PR head 检查 |

### Task 1 内置基线与快照类型

**文件**　修改 core 的 `pricing.rs` 和 `budget.rs`。新增 `crates/arbitrate-llm/src/opencatalog.rs` 与 `crates/arbitrate-llm/tests/opencatalog_baseline.rs`。在 `crates/arbitrate-llm/src/lib.rs` 注册公开目录模块。

**接口**　`Model` 持有动态 id 和 label。`Row` 是供菜单使用的拥有所有权的投影。`Snapshot` 的 `fetched_at` 为 Unix 秒，`None` 表示内置快照。判断时刻由调用者注入，24 小时和 7 天的界限均为严格小于。未来时间视为不可用。core 查询 `embedded_rate(&str) -> Option<ModelPricing>` 与 `embedded_limit(&str) -> Option<i64>` 只读编译表，避免新建基线时继承既有覆盖值。

- [x] **写基线与时间边界测试。** 写入 `crates/arbitrate-llm/tests/opencatalog_baseline.rs`。

```rust
use std::collections::BTreeMap;

use arbitrate_core::{budget, pricing};
use arbitrate_llm::opencatalog::{Snapshot, embedded};

#[test]
fn embedded_catalogue_reads_compiled_tables_even_with_live_overrides() {
    let id = pricing::MODEL_OPENCODE_V41_FLASH;
    let initial = embedded();
    pricing::set_model_rates(BTreeMap::from([(
        id.to_owned(),
        pricing::ModelPricing {
            input_miss_per_mtok: 987.0,
            ..pricing::ModelPricing::default()
        },
    )]));
    budget::set_limits(BTreeMap::from([(id.to_owned(), 77)]));
    let active_rate = pricing::lookup_rate(id);
    let active_context = budget::known(id);
    let from_compiled = embedded();
    pricing::set_model_rates(BTreeMap::new());
    budget::set_limits(BTreeMap::new());

    assert_eq!(active_rate.0.input_miss_per_mtok, 987.0);
    assert_eq!(active_context, (77, true));
    assert_eq!(from_compiled, initial);
    assert!(initial.fetched_at.is_none());
    assert_eq!(initial.models.len(), pricing::OPENCODE_GO_MODELS.len());
    assert_eq!(initial.models[0].id, id);
    for ((model, row), expected) in initial
        .models
        .iter()
        .zip(initial.rows())
        .zip(pricing::OPENCODE_GO_MODELS)
    {
        assert_eq!(row.id, expected.id);
        assert_eq!(row.label, expected.label);
        assert_eq!(model.context, budget::known(expected.id).0);
        assert!(model.context > 0);
        let (rate, known) = pricing::lookup_rate(expected.id);
        assert!(known);
        assert_eq!(model.input_per_mtok, rate.input_miss_per_mtok);
        assert_eq!(model.hit_per_mtok, rate.input_hit_per_mtok);
        assert_eq!(model.output_per_mtok, rate.output_per_mtok);
        assert_eq!(model.free, model.id.ends_with("-free"));
    }
}

#[test]
fn snapshot_uses_strict_age_boundaries_and_rejects_future_times() {
    let models = embedded().models;
    let at = 2_000_000;
    let snapshot = Snapshot {
        fetched_at: Some(at),
        models,
    };
    assert!(!snapshot.fresh(at - 1));
    assert!(!snapshot.usable(at - 1));
    assert!(snapshot.fresh(at));
    assert!(snapshot.fresh(at + 86_399));
    assert!(!snapshot.fresh(at + 86_400));
    assert!(snapshot.usable(at + 86_400));
    assert!(snapshot.usable(at + 604_799));
    assert!(!snapshot.usable(at + 604_800));
    assert!(!embedded().fresh(at));
    assert!(!embedded().usable(at));
    let empty = Snapshot {
        models: Vec::new(),
        ..snapshot
    };
    assert!(empty.fresh(at));
    assert!(!empty.usable(at));
}
```

- [x] **运行 RED。** 执行 `cargo test -p arbitrate-llm --locked --test opencatalog_baseline`，预期报告 crate 尚未导出 `opencatalog`。

- [x] **为编译表提供只读查询。** 将 `pricing.rs` 的私有 `standard_rate` 改为以下公开函数，并将 `lookup_rate` 与 `pricing_for` 中原调用改成 `embedded_rate`。

```rust
/// Returns a compiled rate without consulting runtime overrides.
pub fn embedded_rate(model: &str) -> Option<ModelPricing> {
    STANDARD_RATES
        .iter()
        .find(|(id, _)| *id == model)
        .map(|(_, card)| *card)
}
```

在 `budget.rs` 增加 `embedded_limit`，替换 `known` 的查找原表部分。运行时覆盖优先行为保持原样。

```rust
/// Returns a compiled limit without consulting runtime overrides.
pub fn embedded_limit(model: &str) -> Option<i64> {
    CONTEXT_LIMITS
        .iter()
        .find(|(id, _)| *id == model)
        .map(|(_, limit)| *limit)
}

/// Returns the installed or compiled limit and whether the model is known.
pub fn known(model: &str) -> (i64, bool) {
    if let Some(v) = OVERRIDES
        .read()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(model).copied())
    {
        return (v, true);
    }
    embedded_limit(model).map_or((0, false), |limit| (limit, true))
}
```

- [x] **添加快照类型与公共错误。** 在 `crates/arbitrate-llm/src/lib.rs` 增加 `pub mod opencatalog;`。新建 `crates/arbitrate-llm/src/opencatalog.rs`，写入下列代码。请求、解析和后台任务共用此错误类型。构造传输错误时先调用 reqwest 的 `without_url()`。解码错误只储存分类与位置。诊断前缀的生成由 Task 3 负责。

```rust
use std::error::Error;
use std::fmt;

use arbitrate_core::{budget, pricing};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;

const FRESH_SECONDS: u64 = 24 * 60 * 60;
const USABLE_SECONDS: u64 = 7 * FRESH_SECONDS;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub context: i64,
    pub input_per_mtok: f64,
    pub hit_per_mtok: f64,
    pub output_per_mtok: f64,
    pub free: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub fetched_at: Option<u64>,
    pub models: Vec<Model>,
}

impl Snapshot {
    pub fn fresh(&self, now_unix: u64) -> bool {
        self.age(now_unix).is_some_and(|age| age < FRESH_SECONDS)
    }

    pub fn usable(&self, now_unix: u64) -> bool {
        !self.models.is_empty() && self.age(now_unix).is_some_and(|age| age < USABLE_SECONDS)
    }

    fn age(&self, now_unix: u64) -> Option<u64> {
        now_unix.checked_sub(self.fetched_at?)
    }

    pub fn rows(&self) -> Vec<Row> {
        self.models
            .iter()
            .map(|model| Row {
                id: model.id.clone(),
                label: model.label.clone(),
            })
            .collect()
    }
}

pub fn embedded() -> Snapshot {
    let models = pricing::OPENCODE_GO_MODELS
        .iter()
        .map(|row| {
            let rate = pricing::embedded_rate(row.id).unwrap_or_default();
            Model {
                id: row.id.to_owned(),
                label: row.label.to_owned(),
                context: budget::embedded_limit(row.id).unwrap_or_default(),
                input_per_mtok: rate.input_miss_per_mtok,
                hit_per_mtok: rate.input_hit_per_mtok,
                output_per_mtok: rate.output_per_mtok,
                free: row.id.ends_with("-free"),
            }
        })
        .collect();
    Snapshot { fetched_at: None, models }
}

#[derive(Debug)]
pub enum CatalogError {
    MissingKey,
    RequestConfig,
    Transport(reqwest::Error),
    HttpStatus { status: u16, body_prefix: String },
    BodyTooLarge,
    Decode { category: Category, line: usize, column: usize },
    NoUsableModels,
    BackgroundTask(tokio::task::JoinError),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingKey => f.write_str("OpenCode catalogue requires an API key"),
            Self::RequestConfig => f.write_str("invalid OpenCode catalogue request configuration"),
            Self::Transport(error) => write!(f, "OpenCode catalogue transport failed: {error}"),
            Self::HttpStatus { status, body_prefix } => {
                write!(f, "OpenCode catalogue returned HTTP {status}")?;
                if !body_prefix.is_empty() {
                    write!(f, ": {body_prefix}")?;
                }
                Ok(())
            }
            Self::BodyTooLarge => f.write_str("OpenCode catalogue response exceeds 1 MiB"),
            Self::Decode { category, line, column } => {
                write!(f, "invalid OpenCode catalogue JSON ({category:?}) at {line}:{column}")
            }
            Self::NoUsableModels => f.write_str("OpenCode catalogue has no usable chat models"),
            Self::BackgroundTask(_) => f.write_str("OpenCode catalogue publish task failed"),
        }
    }
}

impl Error for CatalogError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::BackgroundTask(error) => Some(error),
            _ => None,
        }
    }
}
```

- [x] **运行 GREEN 并提交。** 基线测试、core 费率/窗口/锁定成本回归全部通过。

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-core --locked --test pricing --test budget --test cache
cargo test -p arbitrate-llm --locked --test opencatalog_baseline
git diff --check
git add -- crates/arbitrate-core/src/pricing.rs crates/arbitrate-core/src/budget.rs crates/arbitrate-llm/src/lib.rs crates/arbitrate-llm/src/opencatalog.rs crates/arbitrate-llm/tests/opencatalog_baseline.rs
git commit -m "feat(llm): 定义 OpenCode 目录快照和内置基线"
```

### Task 2 解析目录、保留顺序并生成标签

**文件**

- 修改 `crates/arbitrate-llm/src/opencatalog.rs`，声明 wire 子模块并导出函数。
- 新建 `crates/arbitrate-llm/src/opencatalog/wire.rs`。
- 新建 `crates/arbitrate-llm/tests/opencatalog_parse.rs`。

**接口**　`parse(body: &[u8], now_unix: u64) -> Result<Snapshot, CatalogError>` 接收合成或 HTTP JSON，使用调用方传入的 Unix 秒。先校验整包 UTF-8 再做结构解析（避免被 `IgnoredAny` 跳过的字段藏匿无效 UTF-8）。协议检查只看 `api` 中的键，值可为任意 JSON。缺失和 null 字段使用零值。复用共享 `WireObject` 拒绝以数组替代对象，已声明字段的错误类型属于解码失败。API 构造和解析都不读全局覆盖表。归并沿用固定提交的重复规则，内置 id 取最后一条可用行，新增 id 取第一条可用行。若有限数相乘溢出，该行属于不可用行。若所有行都被过滤，返回 `NoUsableModels`，以便刷新保留当前目录。

- [x] **步骤 1　编写解析契约测试**

```rust
use arbitrate_llm::opencatalog::{CatalogError, Snapshot, parse};
use serde_json::{Value, json};

fn model(id: &str, name: &str) -> Value {
    json!({"id": id, "name": name, "type": "chat", "api": {"chat-completions": null}})
}

fn parse_models(rows: &[Value]) -> Result<Snapshot, CatalogError> {
    parse(&serde_json::to_vec(&json!({ "data": rows })).unwrap(), 42)
}

#[test]
fn filters_scales_prices_and_merges_in_stable_order() {
    let mut paid = model("deepseek-v4.1-flash", "Paid");
    paid["cost"] = json!({
        "text": {"input": {"price": 2, "cache": {"read": 0.25}}, "output": {"price": 8}},
        "multipliers": [null, {"factor": 0.5}, {"factor": 3}, {"factor": 2}]
    });
    paid["limit"] = json!({"context": 256999});
    paid["modalities"] = json!({"input": ["text/plain", null, "video/mp4", "image/png"]});
    let mut free = model("new-first", "New");
    free["cost"] = json!({
        "text": {"input": {"cache": {"read": 0.25}}, "output": null},
        "multipliers": [{"factor": 0.5}, {"factor": -4}]
    });
    free["limit"] = json!({"context": 2000000});
    free["modalities"] = json!({"input": ["image/png"]});
    let snapshot = parse_models(&[
        free,
        model("glm-5.3", "Embedded later"),
        model("deepseek-v4.1-flash", "Old duplicate"),
        Value::Null,
        model("", "Missing id"),
        json!({"id": "image", "type": "image", "api": {"chat-completions": {}}}),
        json!({"id": "wrong-api", "type": "chat", "api": {"responses": {}}}),
        json!({"id": "missing-api", "type": "chat"}),
        model("new-second", "Next"),
        model("new-first", "Ignored duplicate"),
        paid,
    ])
    .unwrap();

    assert_eq!(snapshot.fetched_at, Some(42));
    let ids: Vec<_> = snapshot.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["deepseek-v4.1-flash", "glm-5.3", "new-first", "new-second"]);
    let paid = &snapshot.models[0];
    assert_eq!(paid.label, "256K ctx · vision · Paid");
    assert_eq!(paid.context, 256999);
    assert_eq!((paid.input_per_mtok, paid.hit_per_mtok, paid.output_per_mtok), (6.0, 0.75, 24.0));
    assert!(!paid.free);
    let free = &snapshot.models[2];
    assert_eq!(free.label, "free · 1M ctx · vision · New");
    assert_eq!((free.input_per_mtok, free.hit_per_mtok, free.output_per_mtok), (0.0, 0.25, 0.0));
    assert!(free.free);
}

#[test]
fn labels_handle_context_and_unicode_scalar_boundaries() {
    for (context, prefix) in [
        (-1, "free · "),
        (999, "free · "),
        (1000, "free · 1K ctx · "),
        (999999, "free · 999K ctx · "),
        (1000000, "free · 1M ctx · "),
    ] {
        for length in [54, 55, 56] {
            let name = "界".repeat(length - prefix.chars().count());
            let mut row = model("label", &name);
            row["limit"] = json!({"context": context});
            row["modalities"] = json!({"input": ["image", "video", "application/image/png"]});
            let snapshot = parse_models(&[row]).unwrap();
            let full = format!("{prefix}{name}");
            let expected = if length > 55 {
                format!("{}…", full.chars().take(54).collect::<String>())
            } else {
                full
            };
            assert_eq!(snapshot.models[0].label, expected);
        }
    }
}

#[test]
fn decode_and_no_usable_models_are_distinct() {
    for bad in [
        &b"not-json"[..],
        &b"[]"[..],
        &b"[null]"[..],
        &br#"{"data":[["id","name","chat",{"chat-completions":{}},null,null,null]]}"#[..],
        &br#"{"data":[{"cost":[null,null]}]}"#[..],
        &b"{\"data\":{}}"[..],
        &b"{\"data\":[{\"id\":42}]}"[..],
        &b"{\"data\":[{\"cost\":{\"multipliers\":[{\"factor\":1e999}]}}]}"[..],
        &b"{\"data\":[{\"id\":\"ok\",\"type\":\"chat\",\"api\":{\"chat-completions\":\"\xff\"}}]}"[..],
        &b"{\"unknown\":\"\xff\",\"data\":[{\"id\":\"ok\",\"type\":\"chat\",\"api\":{\"chat-completions\":{}}}]}"[..],
    ] {
        assert!(matches!(parse(bad, 42), Err(CatalogError::Decode { .. })));
    }
    for empty in [b"{}".as_slice(), b"null", b"{\"data\":null}", b"{\"data\":[]}"] {
        assert!(matches!(parse(empty, 42), Err(CatalogError::NoUsableModels)));
    }
}

#[test]
fn overflowing_rates_cannot_enter_a_snapshot() {
    for cost in [
        json!({"text": {"input": {"price": 1e308}}, "multipliers": [{"factor": 2}]}),
        json!({"text": {"input": {"cache": {"read": 1e308}}}, "multipliers": [{"factor": 2}]}),
        json!({"text": {"output": {"price": 1e308}}, "multipliers": [{"factor": 2}]}),
    ] {
        let mut invalid = model("invalid-price", "");
        invalid["cost"] = cost;
        assert!(matches!(parse_models(&[invalid.clone()]), Err(CatalogError::NoUsableModels)));
        let mixed = parse_models(&[invalid, model("usable", "")]).unwrap();
        assert_eq!(mixed.models.len(), 1);
        assert_eq!(mixed.models[0].id, "usable");
    }
}
```

- [x] **步骤 2　核验 RED**

运行 `cargo test -p arbitrate-llm --locked --test opencatalog_parse`。预期因 `opencatalog::parse` 尚未导出而编译失败。

- [x] **步骤 3　实现 wire 解析**

在 `crates/arbitrate-llm/src/opencatalog.rs` 加入

```rust
mod wire;

pub use wire::parse;
```

完整的 `crates/arbitrate-llm/src/opencatalog/wire.rs`

```rust
use std::collections::HashMap;

use arbitrate_core::pricing::OPENCODE_GO_MODELS;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::error::Category;

use crate::sse::WireObject;

use super::{CatalogError, Model, Snapshot};

const MAX_LABEL_CHARS: usize = 55;

#[derive(Deserialize)]
struct WireList {
    data: Option<Vec<Option<WireObject<WireModel>>>>,
}

#[derive(Deserialize)]
struct WireModel {
    id: Option<String>,
    name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    api: Option<HashMap<String, IgnoredAny>>,
    cost: Option<WireObject<WireCost>>,
    limit: Option<WireObject<WireLimit>>,
    modalities: Option<WireObject<WireModalities>>,
}

#[derive(Default, Deserialize)]
struct WireCost {
    text: Option<WireObject<WireText>>,
    multipliers: Option<Vec<Option<WireObject<WireMultiplier>>>>,
}

#[derive(Default, Deserialize)]
struct WireText {
    input: Option<WireObject<WireInput>>,
    output: Option<WireObject<WireOutput>>,
}

#[derive(Default, Deserialize)]
struct WireInput {
    price: Option<f64>,
    cache: Option<WireObject<WireCache>>,
}

#[derive(Deserialize)]
struct WireOutput {
    price: Option<f64>,
}

#[derive(Deserialize)]
struct WireCache {
    read: Option<f64>,
}

#[derive(Deserialize)]
struct WireMultiplier {
    factor: Option<f64>,
}

#[derive(Deserialize)]
struct WireLimit {
    context: Option<i64>,
}

#[derive(Deserialize)]
struct WireModalities {
    input: Option<Vec<Option<String>>>,
}

/// Normalize the keyed endpoint's chat-completions models.
pub fn parse(body: &[u8], now_unix: u64) -> Result<Snapshot, CatalogError> {
    let text = std::str::from_utf8(body).map_err(|error| {
        let valid = &body[..error.valid_up_to()];
        let line = valid.iter().filter(|&&byte| byte == b'\n').count() + 1;
        let tail = valid.rsplit(|&byte| byte == b'\n').next().unwrap_or_default();
        let column = std::str::from_utf8(tail).map_or(tail.len(), |s| s.chars().count()) + 1;
        CatalogError::Decode {
            category: Category::Syntax,
            line,
            column,
        }
    })?;
    let list: Option<WireObject<WireList>> =
        serde_json::from_str(text).map_err(|error| CatalogError::Decode {
            category: error.classify(),
            line: error.line(),
            column: error.column(),
        })?;
    let Some(WireObject(list)) = list else {
        return Err(CatalogError::NoUsableModels);
    };
    let fetched: Vec<_> = list
        .data
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|WireObject(model)| normalize(model))
        .collect();
    if fetched.is_empty() {
        return Err(CatalogError::NoUsableModels);
    }
    Ok(Snapshot {
        fetched_at: Some(now_unix),
        models: merge(&fetched),
    })
}

fn normalize(row: WireModel) -> Option<Model> {
    let id = row.id.filter(|id| !id.is_empty())?;
    if row.kind.as_deref() != Some("chat") || !row.api?.contains_key("chat-completions") {
        return None;
    }

    let cost = row.cost.map(|value| value.0).unwrap_or_default();
    let factor = cost
        .multipliers
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|WireObject(multiplier)| multiplier.factor)
        .fold(1.0, f64::max);
    let text = cost.text.map(|value| value.0).unwrap_or_default();
    let input = text.input.map(|value| value.0).unwrap_or_default();
    let base_input = input.price.unwrap_or_default();
    let base_output = text.output.and_then(|WireObject(output)| output.price).unwrap_or_default();
    let free = base_input == 0.0 && base_output == 0.0;
    let input_per_mtok = base_input * factor;
    let hit_per_mtok = input.cache.and_then(|WireObject(cache)| cache.read).unwrap_or_default() * factor;
    let output_per_mtok = base_output * factor;
    if ![input_per_mtok, hit_per_mtok, output_per_mtok]
        .into_iter()
        .all(f64::is_finite)
    {
        return None;
    }

    let context = row.limit.and_then(|WireObject(limit)| limit.context).unwrap_or_default();
    let vision = row
        .modalities
        .and_then(|WireObject(modalities)| modalities.input)
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .any(|value| value.starts_with("image/") || value.starts_with("video/"));
    Some(Model {
        id,
        label: label(row.name.unwrap_or_default(), context, vision, free),
        context,
        input_per_mtok,
        hit_per_mtok,
        output_per_mtok,
        free,
    })
}

fn merge(fetched: &[Model]) -> Vec<Model> {
    let mut by_id: HashMap<_, _> = fetched.iter().map(|model| (model.id.as_str(), model)).collect();
    let mut models = Vec::with_capacity(by_id.len());
    for row in OPENCODE_GO_MODELS {
        if let Some(model) = by_id.remove(row.id) {
            models.push(model.clone());
        }
    }
    for model in fetched {
        if by_id.remove(model.id.as_str()).is_some() {
            models.push(model.clone());
        }
    }
    models
}

fn label(name: String, context: i64, vision: bool, free: bool) -> String {
    let mut parts = Vec::with_capacity(4);
    if free {
        parts.push("free".to_owned());
    }
    if context >= 1_000_000 {
        parts.push("1M ctx".to_owned());
    } else if context >= 1_000 {
        parts.push(format!("{}K ctx", context / 1_000));
    }
    if vision {
        parts.push("vision".to_owned());
    }
    if !name.is_empty() {
        parts.push(name);
    }

    let label = parts.join(" · ");
    if label.chars().count() <= MAX_LABEL_CHARS {
        return label;
    }
    let prefix: String = label.chars().take(MAX_LABEL_CHARS - 1).collect();
    format!("{}…", prefix.trim())
}
```

- [x] **步骤 4　核验 GREEN**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked --test opencatalog_parse
git diff --check
```

预期 4 项解析测试通过。

- [x] **步骤 5　提交**

```sh
git add -- crates/arbitrate-llm/src/opencatalog.rs crates/arbitrate-llm/src/opencatalog/wire.rs crates/arbitrate-llm/tests/opencatalog_parse.rs
git commit -m "feat(llm): 解析 OpenCode Go 模型目录"
```

### Task 3 鉴权获取与响应体上限

**文件**

- 修改 `crates/arbitrate-llm/src/opencatalog.rs`，声明 fetch 子模块并导出客户端。
- 新建 `crates/arbitrate-llm/src/opencatalog/fetch.rs`。
- 新建 `crates/arbitrate-llm/tests/opencatalog_fetch.rs`，复用根目录的 `tests/support/mock_http.rs`。

**接口**　`DEFAULT_MODELS_URL` 固定为 `https://opencode.ai/inference/go/v1/models`。`default_client(use_system_proxy: bool) -> Result<CatalogClient, CatalogError>` 使用 5 秒超时。`CatalogClient::with_options(base: reqwest::Url, client: TransportClient, timeout: Duration) -> Result<Self, CatalogError>` 接收目录 base，例如 `/inference/go/v1`，并固定拼接 `models`。`CatalogClient::fetch(&self, api_key: &str) -> Result<Snapshot, CatalogError>` 是异步单次请求，读取完成功响应才取 Unix 秒。请求复用共享 UA，并由 `TransportClient` 保证禁重试、禁跟随重定向和排除默认 session 头。该构造器接受 HTTP(S) URL，拒绝用户凭据、query 和 fragment。

- [x] **步骤 1　编写回环 HTTP 测试**

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_llm::opencatalog::{CatalogClient, CatalogError, DEFAULT_MODELS_URL};
use arbitrate_llm::transport::TransportClient;
use mock_http::{MockHttp, Reply};
use reqwest::{Url, header::HeaderMap};

const KEY: &str = "fixture-catalog-key";
const VALID: &str = r#"{"data":[{"id":"fixture-model","type":"chat","api":{"chat-completions":{}}}]}"#;
const LIMIT: usize = 1 << 20;

fn client(server: &MockHttp, timeout: Duration) -> CatalogClient {
    let base = Url::parse(&format!("http://{}/fixture/go/v1", server.addr)).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-opencode-session", "must-not-send".parse().unwrap());
    CatalogClient::with_options(base, TransportClient::new(headers, false).unwrap(), timeout).unwrap()
}

fn fixture_client(server: &MockHttp) -> CatalogClient {
    client(server, Duration::from_secs(5))
}

#[tokio::test]
async fn sends_a_single_authenticated_get_with_catalog_headers() {
    assert_eq!(DEFAULT_MODELS_URL, "https://opencode.ai/inference/go/v1/models");
    let server = MockHttp::start(vec![Reply::Json { status: 200, body: VALID.into() }]);
    let snapshot = fixture_client(&server).fetch(&format!(" {KEY} ")).await.unwrap();
    assert!(snapshot.fetched_at.is_some_and(|ts| ts > 0));
    assert_eq!(snapshot.models[0].id, "fixture-model");

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/fixture/go/v1/models");
    assert!(request.raw_body.is_empty());
    let values = |name| {
        request.headers.iter().filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice()).collect::<Vec<_>>()
    };
    let bearer = format!("Bearer {KEY}");
    let expected_ua = if cfg!(debug_assertions) {
        "arbitrate/dev"
    } else {
        concat!("arbitrate/", env!("CARGO_PKG_VERSION"))
    };
    assert_eq!(values("authorization"), [bearer.as_bytes()]);
    assert_eq!(values("accept"), [b"application/json"]);
    assert_eq!(values("user-agent"), [expected_ua.as_bytes()]);
    assert!(values("x-opencode-session").is_empty());
}

#[tokio::test]
async fn rejects_missing_or_invalid_key_before_sending() {
    let server = MockHttp::start(vec![]);
    let client = fixture_client(&server);
    for key in ["", "  "] {
        assert!(matches!(client.fetch(key).await, Err(CatalogError::MissingKey)));
    }
    let err = client.fetch("synthetic\ninvalid").await.unwrap_err();
    assert!(matches!(err, CatalogError::RequestConfig));
    assert!(!format!("{err:?} {err}").contains("synthetic"));
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn validates_base_url_before_fetch() {
    for invalid in [
        "file:///fixture",
        "https://user:pass@example.test/v1",
        "https://example.test/v1?key=diagnostic-secret",
        "https://example.test/v1#fragment",
    ] {
        let transport = TransportClient::new(HeaderMap::new(), false).unwrap();
        let url = Url::parse(invalid).unwrap();
        assert!(matches!(
            CatalogClient::with_options(url, transport, Duration::from_secs(1)),
            Err(CatalogError::RequestConfig)
        ));
    }
}

#[tokio::test]
async fn retains_status_and_sanitizes_a_bounded_error_prefix() {
    let server = MockHttp::start(vec![
        Reply::Json { status: 403, body: format!("Access denied. Reflected {KEY} end.") },
        Reply::Json { status: 403, body: format!("{}{KEY}", "x".repeat(507)) },
        Reply::Truncated { status: 503, prefix: b"upstream unavailable".to_vec(), missing: 12 },
        Reply::Json { status: 403, body: format!("{}界tail", "x".repeat(511)) },
        Reply::Json { status: 403, body: format!("{}😀tail", "x".repeat(509)) },
        Reply::Json { status: 403, body: "Access denied; check proof".into() },
    ]);
    let client = fixture_client(&server);
    for (expected_status, expected_body) in [
        (403, "Access denied. Reflected".to_owned()),
        (403, "x".repeat(507)),
        (503, "upstream unavailable".to_owned()),
        (403, "x".repeat(511)),
        (403, "x".repeat(509)),
        (403, "Access denied; check proof".to_owned()),
    ] {
        let err = client.fetch(KEY).await.unwrap_err();
        assert!(!format!("{err:?} {err}").contains(KEY));
        let CatalogError::HttpStatus { status, body_prefix } = err else {
            panic!("expected HTTP status: {err:?}");
        };
        assert_eq!(status, expected_status);
        assert_eq!(body_prefix, expected_body);
        assert!(body_prefix.len() <= 512);
    }
    assert_eq!(server.requests.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn redacts_json_escaped_bearer_echo() {
    let key = r#"fixture\with"quote"#;
    let body = serde_json::json!({"detail": key}).to_string();
    let unicode_escaped = format!(r#"{{"detail":"\u0066{}"}}"#, &KEY[1..]);
    let incomplete_escape = r#"{"detail":"safe \u006"#.to_owned();
    let server = MockHttp::start(vec![
        Reply::Json { status: 403, body },
        Reply::Json { status: 403, body: unicode_escaped },
        Reply::Json { status: 403, body: incomplete_escape },
    ]);
    let client = fixture_client(&server);
    for (sent_key, expected) in [
        (key, r#"{"detail":""#),
        (KEY, r#"{"detail":""#),
        (KEY, r#"{"detail":"safe"#),
    ] {
        let err = client.fetch(sent_key).await.unwrap_err();
        let CatalogError::HttpStatus { status, body_prefix } = err else {
            panic!("expected HTTP status error");
        };
        assert_eq!(status, 403);
        assert_eq!(body_prefix, expected);
    }
}

#[tokio::test]
async fn reports_timeouts_mid_body_disconnects_and_bad_json() {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let delayed = MockHttp::start(vec![Reply::PausedHeaders { release: release.clone() }]);
    let timed = client(&delayed, Duration::from_secs(1)).fetch(KEY).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(matches!(timed, Err(CatalogError::Transport(err)) if err.is_timeout()));
    assert_eq!(delayed.requests.lock().unwrap().len(), 1);

    let server = MockHttp::start(vec![
        Reply::Truncated { status: 200, prefix: VALID.as_bytes().to_vec(), missing: 1 },
        Reply::Json { status: 200, body: format!("{{\"data\":[{{\"id\":\"reflected\",\"type\":\"chat\",\"limit\":{{\"context\":\"{KEY}\"}}}}]}}") },
    ]);
    let client = fixture_client(&server);
    assert!(matches!(client.fetch(KEY).await, Err(CatalogError::Transport(_))));
    let err = client.fetch(KEY).await.unwrap_err();
    assert!(matches!(err, CatalogError::Decode { .. }));
    assert!(!format!("{err:?} {err}").contains(KEY));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn accepts_exact_limit_and_rejects_extra_bytes_even_after_valid_json() {
    let exactly = format!("{VALID}{}", " ".repeat(LIMIT - VALID.len()));
    let server = MockHttp::start(vec![
        Reply::Json { status: 200, body: exactly.clone() },
        Reply::Json { status: 200, body: format!("{exactly} ") },
        // A chunked body exercises the limit when Content-Length is absent.
        Reply::Sse { chunks: vec![exactly, " ".into()], delay_ms: 0 },
    ]);
    let client = fixture_client(&server);
    assert_eq!(client.fetch(KEY).await.unwrap().models.len(), 1);
    for _ in 0..2 {
        assert!(matches!(client.fetch(KEY).await, Err(CatalogError::BodyTooLarge)));
    }
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}
```

- [x] **步骤 2　核验 RED**

运行 `cargo test -p arbitrate-llm --locked --test opencatalog_fetch`。预期因客户端和常量尚未导出而编译失败。

- [x] **步骤 3　实现固定端点获取**

在 `crates/arbitrate-llm/src/opencatalog.rs` 加入

```rust
mod fetch;

pub use fetch::{CatalogClient, DEFAULT_MODELS_URL, default_client};
```

成功体读取到 EOF，并在任意块导致累计字节超过 1 MiB 时返回 `BodyTooLarge`。非 2xx 只保留至多 512 原始字节，流错误仍返回已收到的状态。先在原始字节上移除完整 key（截断时同步移除尾部残缺 key 前缀与不完整 UTF-8 尾部字节），再按 JSON 字符串转义解码后的字符串值判定并截断（覆盖 `\uXXXX`、代理对、`\/`、`\\`、`\"` 等转义，无法安全判定的残缺或非法转义直接截断省略）。Header 被标记为敏感，传输错误丢弃 URL，解码错误只留分类和位置。

完整的 `crates/arbitrate-llm/src/opencatalog/fetch.rs`

```rust
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Method, Response, Url};

use crate::transport::{DEFAULT_CATALOG_TIMEOUT, Transport, TransportClient};

use super::{CatalogError, Snapshot, parse};

pub const DEFAULT_MODELS_URL: &str = "https://opencode.ai/inference/go/v1/models";
const MODELS_PATH: &str = "models";
const MAX_BODY_BYTES: usize = 1 << 20;
const MAX_ERROR_BYTES: usize = 512;

#[derive(Clone)]
pub struct CatalogClient {
    transport: Transport,
}

pub fn default_client(use_system_proxy: bool) -> Result<CatalogClient, CatalogError> {
    let mut base = Url::parse(DEFAULT_MODELS_URL).map_err(|_| CatalogError::RequestConfig)?;
    base.path_segments_mut()
        .map_err(|_| CatalogError::RequestConfig)?
        .pop()
        .push("");
    let client = TransportClient::new(HeaderMap::new(), use_system_proxy)
        .map_err(transport_error)?;
    CatalogClient::with_options(base, client, DEFAULT_CATALOG_TIMEOUT)
}

impl CatalogClient {
    pub fn with_options(
        base: Url,
        client: TransportClient,
        timeout: Duration,
    ) -> Result<Self, CatalogError> {
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(CatalogError::RequestConfig);
        }
        Ok(Self {
            transport: Transport::new(client, base, timeout),
        })
    }

    pub async fn fetch(&self, api_key: &str) -> Result<Snapshot, CatalogError> {
        let api_key = api_key.trim();
        if api_key.is_empty() {
            return Err(CatalogError::MissingKey);
        }
        let mut authorization = HeaderValue::try_from(format!("Bearer {api_key}"))
            .map_err(|_| CatalogError::RequestConfig)?;
        authorization.set_sensitive(true);
        let mut response = self
            .transport
            .request(Method::GET, MODELS_PATH)
            .map_err(|_| CatalogError::RequestConfig)?
            .header(AUTHORIZATION, authorization)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(transport_error)?;

        let status = response.status();
        if !status.is_success() {
            return Err(CatalogError::HttpStatus {
                status: status.as_u16(),
                body_prefix: error_prefix(&mut response, api_key).await,
            });
        }
        if response.content_length().is_some_and(|len| len > MAX_BODY_BYTES as u64) {
            return Err(CatalogError::BodyTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > MAX_BODY_BYTES - body.len() {
                return Err(CatalogError::BodyTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let now_unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        parse(&body, now_unix)
    }
}

fn transport_error(error: reqwest::Error) -> CatalogError {
    CatalogError::Transport(error.without_url())
}

async fn error_prefix(response: &mut Response, api_key: &str) -> String {
    let mut raw = Vec::new();
    let mut cut = false;
    while raw.len() < MAX_ERROR_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = MAX_ERROR_BYTES - raw.len();
                if chunk.len() > remaining {
                    raw.extend_from_slice(&chunk[..remaining]);
                    cut = true;
                    break;
                }
                raw.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => {
                cut = true;
                break;
            }
        }
    }
    if !cut && raw.len() == MAX_ERROR_BYTES {
        cut = true;
    }

    let mut end = before_secret(&raw, api_key.as_bytes(), cut);
    if cut && end == raw.len() {
        end = trim_incomplete_utf8_tail(&raw[..end]);
    }
    let text = String::from_utf8_lossy(&raw[..end]);
    let unescaped_end = before_unescaped_secret(&text, api_key, cut);
    let mut end = unescaped_end.min(MAX_ERROR_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim().to_owned()
}

fn before_secret(bytes: &[u8], secret: &[u8], cut: bool) -> usize {
    if let Some(start) = bytes.windows(secret.len()).position(|part| part == secret) {
        return start;
    }
    if !cut {
        return bytes.len();
    }
    // A cut body can end partway through a reflected key.
    let shared = (1..=bytes.len().min(secret.len() - 1))
        .rev()
        .find(|&len| bytes.ends_with(&secret[..len]))
        .unwrap_or_default();
    bytes.len() - shared
}

fn before_unescaped_secret(text: &str, secret: &str, cut: bool) -> usize {
    if !text.contains('\\') {
        return text.len();
    }
    let mut decoded = String::with_capacity(text.len());
    let mut origins = Vec::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    let mut stop_at = text.len();

    while let Some((start, ch)) = chars.next() {
        if ch != '\\' {
            push_mapped(&mut decoded, &mut origins, ch, start);
            continue;
        }
        let Some((_, esc)) = chars.next() else {
            stop_at = start;
            break;
        };
        let value = match esc {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'b' => '\u{0008}',
            'f' => '\u{000C}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let Some(unit) = take_hex4(&mut chars) else {
                    stop_at = start;
                    break;
                };
                if (0xD800..=0xDBFF).contains(&unit) {
                    let paired = chars.next().is_some_and(|(_, c)| c == '\\')
                        && chars.next().is_some_and(|(_, c)| c == 'u');
                    let Some(low) = paired
                        .then(|| take_hex4(&mut chars))
                        .flatten()
                        .filter(|low| (0xDC00..=0xDFFF).contains(low))
                    else {
                        stop_at = start;
                        break;
                    };
                    let code =
                        0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    let Some(scalar) = char::from_u32(code) else {
                        stop_at = start;
                        break;
                    };
                    scalar
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    stop_at = start;
                    break;
                } else {
                    let Some(scalar) = char::from_u32(u32::from(unit)) else {
                        stop_at = start;
                        break;
                    };
                    scalar
                }
            }
            _ => {
                stop_at = start;
                break;
            }
        };
        push_mapped(&mut decoded, &mut origins, value, start);
    }

    if let Some(pos) = decoded.find(secret) {
        return origins[pos];
    }
    if cut {
        let max = decoded.len().min(secret.len().saturating_sub(1));
        if let Some(len) = (1..=max)
            .rev()
            .find(|&len| decoded.as_bytes().ends_with(&secret.as_bytes()[..len]))
        {
            return origins[decoded.len() - len];
        }
    }
    stop_at
}

fn push_mapped(decoded: &mut String, origins: &mut Vec<usize>, ch: char, start: usize) {
    let mut buf = [0u8; 4];
    let encoded = ch.encode_utf8(&mut buf);
    decoded.push_str(encoded);
    origins.resize(decoded.len(), start);
}

fn take_hex4(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>) -> Option<u16> {
    let mut value = 0u16;
    for _ in 0..4 {
        let (_, ch) = chars.next()?;
        let digit = ch.to_digit(16)?;
        value = (value << 4) | digit as u16;
    }
    Some(value)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> usize {
    let start = bytes.len().saturating_sub(3);
    for idx in (start..bytes.len()).rev() {
        let byte = bytes[idx];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let expected = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return bytes.len(),
        };
        return if bytes.len() - idx < expected {
            idx
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_request_uses_the_production_url_and_five_second_budget() {
        let request = default_client(false)
            .unwrap()
            .transport
            .request(Method::GET, MODELS_PATH)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://opencode.ai/inference/go/v1/models"
        );
        assert_eq!(request.timeout(), Some(&Duration::from_secs(5)));
    }
}
```

- [x] **步骤 4　核验 GREEN**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked --test opencatalog_fetch --test opencatalog_parse
cargo test -p arbitrate-llm --locked --lib default_request_uses_the_production_url_and_five_second_budget
git diff --check
```

预期回环及配置 7 项、解析 4 项、默认请求 1 项通过。

- [x] **步骤 5　提交**

```sh
git add -- crates/arbitrate-llm/src/opencatalog.rs crates/arbitrate-llm/src/opencatalog/fetch.rs crates/arbitrate-llm/tests/opencatalog_fetch.rs
git commit -m "feat(llm): 鉴权获取 OpenCode Go 模型目录"
```

### Task 4 OpenCode 目录缓存与启用开关

**文件**

- 新建 `crates/arbitrate-llm/src/opencatalog/cache.rs`，实现文件读写、开关和离线单元测试。
- 修改 `crates/arbitrate-llm/src/opencatalog.rs`，声明私有 `cache` 模块并导出接口。

**接口与约束**

- 使用 Task 1 的 `Snapshot { fetched_at: Option<u64>, models: Vec<Model> }` 和 `Model`，以 Rust 快照的 JSON 表示写盘。时间戳为可选的 Unix 秒。保留 `None` 供嵌入快照使用，M2 装载时使用 Task 1 的 `usable(now)` 判断可用性。
- `cache_path(paths: &arbitrate_core::paths::Paths) -> PathBuf` 返回 `<arbitrate home>/opencode-catalog.json`，尊重由调用者解析的 `SEEK_HOME`。
- `load_cached(path: &Path) -> Option<Snapshot>` 在缺失、读失败、JSON 无法解码或零模型时返回 `None`。
- `save_cached(path: &Path, snapshot: &Snapshot) -> io::Result<()>` 在同目录排他创建临时文件，写完关闭后一次性替换目标。Task 5 在异步执行器的阻塞线程上调用它，并在内存安装成功后对写盘采取尽力而为的策略。
- `enabled() -> bool` 读取 `SEEK_OPENCODE_CATALOG`，委托 `enabled_from(value: Option<&str>) -> bool`。纯函数去除首尾空白并按 ASCII 忽略大小写匹配 `off`、`0`、`false`、`no`。缺省启用。
- 复用已有依赖。原子写沿用 `arbitrate-core/src/config.rs` 中同目录临时文件的命名、排他创建和重命名约定。缓存模块独立处理自身的 I/O 错误。原生 Windows CI 覆盖已有目标的替换。

- [x] **步骤 1　声明模块并写失败测试**

在 `crates/arbitrate-llm/src/opencatalog.rs` 中加入以下声明。

```rust
mod cache;

pub use cache::{cache_path, enabled, enabled_from, load_cached, save_cached};
```

将以下测试写入 `crates/arbitrate-llm/src/opencatalog/cache.rs`。

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencatalog::{Model, Snapshot};
    use arbitrate_core::paths::Paths;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let root = std::env::temp_dir()
                    .join(format!("arbitrate-opencatalog-test-{}-{n}", std::process::id()));
                match fs::create_dir(&root) {
                    Ok(()) => return Self(root),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => panic!("create temporary catalogue test root: {err}"),
                }
            }
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn snapshot(id: &str, fetched_at: Option<u64>) -> Snapshot {
        Snapshot {
            fetched_at,
            models: vec![Model {
                id: id.into(),
                label: format!("Label for {id}"),
                context: 200_000,
                input_per_mtok: 0.5,
                hit_per_mtok: 0.1,
                output_per_mtok: 1.25,
                free: false,
            }],
        }
    }

    #[test]
    fn cache_path_and_round_trip_replace() {
        let root = TempRoot::new();
        let home = root.0.join("injected-home");
        let path = cache_path(&Paths::from_root(&home));
        assert_eq!(path, home.join("opencode-catalog.json"));
        assert!(!home.exists());
        let first = snapshot("first", None);
        save_cached(&path, &first).unwrap();
        assert_eq!(load_cached(&path), Some(first));

        let second = snapshot("second", Some(1_700_000_000));
        save_cached(&path, &second).unwrap();
        assert_eq!(load_cached(&path), Some(second));
        assert_eq!(fs::read_dir(home).unwrap().count(), 1);
    }

    #[test]
    fn cache_misses_on_missing_damaged_empty_and_unreadable_data() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        assert_eq!(load_cached(&path), None);
        fs::write(&path, b"{").unwrap();
        assert_eq!(load_cached(&path), None);
        fs::write(&path, br#"{"fetched_at":20,"models":[]}"#).unwrap();
        assert_eq!(load_cached(&path), None);

        let blocked = path.join("opencode-catalog.json");
        assert_eq!(load_cached(&blocked), None);
        assert!(save_cached(&blocked, &snapshot("next", Some(21))).is_err());
    }

    #[test]
    fn cache_ignores_interrupted_write_and_cleans_up_failed_replace() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        let first = snapshot("first", Some(20));
        save_cached(&path, &first).unwrap();
        let stale = path.with_file_name("opencode-catalog.json.abandoned.tmp");
        fs::write(&stale, b"{").unwrap();
        assert_eq!(load_cached(&path), Some(first));

        let second = snapshot("second", Some(21));
        let blocked = root.0.join("blocked.json");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("keep"), b"existing target").unwrap();
        assert!(save_cached(&blocked, &second).is_err());
        assert_eq!(fs::read(blocked.join("keep")).unwrap(), b"existing target");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 3);

        save_cached(&path, &second).unwrap();
        assert_eq!(load_cached(&path), Some(second));
        assert_eq!(fs::read(stale).unwrap(), b"{");
    }

    #[test]
    fn cache_accepts_concurrent_replacements() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        save_cached(&path, &snapshot("initial", None)).unwrap();
        let first = snapshot("first", Some(20));
        let second = snapshot("second", Some(21));
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                start.wait();
                save_cached(&path, &first)
            });
            let two = scope.spawn(|| {
                start.wait();
                save_cached(&path, &second)
            });
            one.join().unwrap().unwrap();
            two.join().unwrap().unwrap();
        });
        let observed = load_cached(&path).unwrap();
        assert!(observed == first || observed == second);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn cache_rejects_empty_and_non_finite_snapshots_without_touching_existing_file() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        let valid = snapshot("valid", Some(30));
        save_cached(&path, &valid).unwrap();
        let original = fs::read(&path).unwrap();

        let empty = Snapshot {
            fetched_at: Some(31),
            models: Vec::new(),
        };
        let mut nan_input = snapshot("nan", Some(31));
        nan_input.models[0].input_per_mtok = f64::NAN;
        let mut inf_hit = snapshot("inf", Some(31));
        inf_hit.models[0].hit_per_mtok = f64::INFINITY;
        let mut neg_inf_out = snapshot("neg-inf", Some(31));
        neg_inf_out.models[0].output_per_mtok = f64::NEG_INFINITY;

        for invalid in [empty, nan_input, inf_hit, neg_inf_out] {
            let err = save_cached(&path, &invalid).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(load_cached(&path), Some(valid.clone()));
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn enabled_from_matches_only_normalized_disable_values() {
        for value in ["off", "0", "false", "no", " OFF ", "\tFaLsE\n", "No"] {
            assert!(!enabled_from(Some(value)), "{value:?}");
        }
        for value in [None, Some(""), Some(" "), Some("on"), Some("00"), Some("yes")] {
            assert!(enabled_from(value), "{value:?}");
        }
    }
}
```

- [x] **步骤 2　运行 RED**

运行 `cargo test -p arbitrate-llm --locked --lib opencatalog::cache::tests`。预期编译错误指向 `cache` 模块中缺失的五个导出函数。

- [x] **步骤 3　实现缓存与开关**

在 `crates/arbitrate-llm/src/opencatalog/cache.rs` 的测试模块前插入以下代码。临时文件完整写入并同步后关闭，再替换目标（Windows 下对并发替换目标文件时偶发的瞬时共享/访问冲突做有限次短退避重试，目标为目录时立即失败）。若本次写入或替换失败，只清理本次创建的文件。PID 重用导致的旧临时文件重名由 `create_new` 检出，循环使用下一编号。

```rust
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use arbitrate_core::paths::Paths;

use super::Snapshot;

pub fn cache_path(paths: &Paths) -> PathBuf {
    paths.root().join("opencode-catalog.json")
}

fn is_valid_snapshot(snapshot: &Snapshot) -> bool {
    !snapshot.models.is_empty()
        && snapshot.models.iter().all(|model| {
            [model.input_per_mtok, model.hit_per_mtok, model.output_per_mtok]
                .into_iter()
                .all(f64::is_finite)
        })
}

pub fn load_cached(path: &Path) -> Option<Snapshot> {
    let bytes = fs::read(path).ok()?;
    let snapshot: Snapshot = serde_json::from_slice(&bytes).ok()?;
    if !is_valid_snapshot(&snapshot) {
        return None;
    }
    Some(snapshot)
}

pub fn save_cached(path: &Path, snapshot: &Snapshot) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    if !is_valid_snapshot(snapshot) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache snapshot must contain models with finite rates",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache path has no filename"))?;
    let bytes = serde_json::to_vec(snapshot).map_err(io::Error::other)?;
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let (temp, mut file) = loop {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut candidate = name.to_os_string();
        candidate.push(format!(".{}.{n}.tmp", std::process::id()));
        let candidate = path.with_file_name(candidate);
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    };

    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| replace_file(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    fs::rename(temp, path)
}

#[cfg(windows)]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 0..MAX_ATTEMPTS {
        match fs::rename(temp, path) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt + 1 < MAX_ATTEMPTS
                    && !path.is_dir()
                    && (err.kind() == io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(32)) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("loop returns on final attempt")
}

pub fn enabled() -> bool {
    enabled_from(std::env::var("SEEK_OPENCODE_CATALOG").ok().as_deref())
}

pub fn enabled_from(value: Option<&str>) -> bool {
    let value = value.unwrap_or_default().trim();
    !["off", "0", "false", "no"]
        .iter()
        .any(|disabled| value.eq_ignore_ascii_case(disabled))
}
```

- [x] **步骤 4　运行 GREEN**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked --lib opencatalog::cache::tests
git diff --check
```

预期六项缓存与开关测试通过。

- [x] **步骤 5　提交**

```sh
git add -- crates/arbitrate-llm/src/opencatalog.rs crates/arbitrate-llm/src/opencatalog/cache.rs
git commit -m "feat(llm): 添加 OpenCode 目录磁盘缓存和开关"
```

### Task 5 安装 Catalogue、刷新与覆盖生命周期

**文件**

- 修改 `crates/arbitrate-llm/src/opencatalog.rs`，声明子模块并导出 `Catalogue`。
- 新建 `crates/arbitrate-llm/src/opencatalog/catalogue.rs`，管理快照、发布与缓存。
- 新建 `crates/arbitrate-llm/tests/opencatalog_lifecycle.rs`。此测试二进制只设一个写全局覆盖表的用例。

**接口**

- 使用前置任务的 `embedded() -> Snapshot`、`Snapshot::rows(&self) -> Vec<Row>`、`CatalogClient::fetch(&self, api_key: &str) -> Result<Snapshot, CatalogError>`、`load_cached(path: &Path) -> Option<Snapshot>`、`save_cached(path: &Path, snapshot: &Snapshot) -> std::io::Result<()>` 和 `CatalogError::BackgroundTask(tokio::task::JoinError)`。
- 交付 `Catalogue: Clone + Default`，以及 `new() -> Self`、`install(&self, snapshot: Snapshot) -> bool`、`rows(&self) -> Vec<Row>`、`snapshot(&self) -> Snapshot`、`async fn refresh(&self, client: &CatalogClient, api_key: &str, cache_path: Option<&Path>) -> Result<usize, CatalogError>`。
- 首次构造用内置基线初始化进程内 Catalogue，独立构造和克隆均共享同一发布者。M2 在启动编排中调用 `enabled()` 决定是否刷新。发布锁串行化两张覆盖表、当前快照及可选缓存的写入。core 的两张表仍由各自的锁保护，读取多个表面的调用可能跨过一次发布。并发刷新按取得发布锁的次序提交。抓取阶段可取消，已启动的阻塞发布会运行完毕。

- [x] **步骤 1　写生命周期集成测试**

创建 `crates/arbitrate-llm/tests/opencatalog_lifecycle.rs`。

```rust
#[path = "../../../tests/support/mod.rs"]
mod support;

use std::sync::Barrier;
use std::time::Duration;

use arbitrate_core::budget;
use arbitrate_core::cache::Tracker;
use arbitrate_core::pricing::{self, Tier};
use arbitrate_core::types::Usage;
use arbitrate_llm::opencatalog::{
    CatalogClient, Catalogue, Model, Snapshot, embedded, load_cached,
};
use arbitrate_llm::transport::TransportClient;
use reqwest::{Url, header::HeaderMap};
use support::TempRoot;
use support::mock_http::{MockHttp, Reply};

const PROTECTED: [&str; 3] = ["deepseek-flash", "deepseek-v4-pro", "glm-5.3"];
const SHARED: &str = "fixture-locked-cost";
const REMOVED: &str = "fixture-removed";

fn model(id: &str, context: i64, input_per_mtok: f64) -> Model {
    Model {
        id: id.into(),
        label: format!("Fixture {id}"),
        context,
        input_per_mtok,
        hit_per_mtok: 1.0,
        output_per_mtok: 7.0,
        free: false,
    }
}

fn snapshot(models: Vec<Model>) -> Snapshot {
    Snapshot {
        fetched_at: None,
        models,
    }
}

fn assert_rate(id: &str, input: f64) {
    let (card, known) = pricing::lookup_rate(id);
    assert!(known, "{id}");
    assert_eq!(card.input_miss_per_mtok, input);
    assert_eq!(card.input_hit_per_mtok, 1.0);
    assert_eq!(card.output_per_mtok, 7.0);
    assert!(card.no_off_peak_discount);
    assert_eq!(pricing::pricing_for(id, Tier::OffPeak), card);
}

fn assert_unknown(id: &str) {
    assert!(!pricing::lookup_rate(id).1, "{id}");
    assert_eq!(budget::known(id), (0, false));
}

#[tokio::test]
async fn installs_replaces_and_refreshes_a_single_publisher() {
    let protected_floor = PROTECTED.map(|id| {
        (
            pricing::lookup_rate(id),
            pricing::pricing_for(id, Tier::Standard),
            pricing::pricing_for(id, Tier::OffPeak),
            budget::known(id),
        )
    });
    assert!(protected_floor.iter().all(|floor| floor.0.1 && floor.3.1));
    let assert_protected_floor = || {
        for (id, (rate, standard, off_peak, limit)) in PROTECTED.into_iter().zip(protected_floor) {
            assert_eq!(pricing::lookup_rate(id), rate);
            assert_eq!(pricing::pricing_for(id, Tier::Standard), standard);
            assert_eq!(pricing::pricing_for(id, Tier::OffPeak), off_peak);
            assert_eq!(budget::known(id), limit);
        }
    };

    let catalogue = Catalogue::new();
    let reader = catalogue.clone();
    assert_eq!(reader.snapshot(), embedded());
    assert_eq!(reader.rows(), embedded().rows());

    let a = snapshot(vec![model(SHARED, 32_000, 2.0), model(REMOVED, 16_000, 4.0)]);
    assert!(catalogue.install(a.clone()));
    assert_rate(SHARED, 2.0);
    assert_rate(REMOVED, 4.0);
    assert_eq!(budget::known(SHARED), (32_000, true));
    assert_eq!(budget::known(REMOVED), (16_000, true));

    let independently_constructed = Catalogue::default();
    assert_eq!(independently_constructed.snapshot(), a);
    assert_eq!(reader.snapshot(), a);
    assert_rate(SHARED, 2.0);
    assert_eq!(budget::known(SHARED), (32_000, true));

    assert!(!catalogue.install(snapshot(vec![])));
    assert_eq!(reader.snapshot(), a);
    assert_eq!(reader.rows(), a.rows());
    assert_rate(REMOVED, 4.0);
    assert_eq!(budget::known(REMOVED), (16_000, true));

    let tracker = Tracker::new();
    let usage = Usage {
        prompt_tokens: 1_000_000,
        total_tokens: 1_000_000,
        prompt_cache_miss_tokens: 1_000_000,
        ..Usage::default()
    };
    tracker.record(usage, SHARED, Tier::OffPeak);
    assert_eq!(tracker.last_cost(), 2.0);

    let mut items = vec![model(SHARED, 64_000, 5.0), model("", 1, 99.0)];
    items.extend(PROTECTED.map(|id| model(id, 1, 99.0)));
    let mut invalid = model("fixture-invalid-rate", 96_000, f64::NAN);
    invalid.hit_per_mtok = f64::INFINITY;
    items.push(invalid);
    let b = snapshot(items);
    assert!(catalogue.install(b));
    let b_rows = reader.rows();
    assert_eq!(b_rows.first().unwrap().id, SHARED);
    for id in PROTECTED {
        assert!(b_rows.iter().any(|row| row.id == id));
    }
    assert_unknown("");
    assert_unknown(REMOVED);
    assert!(!pricing::lookup_rate("fixture-invalid-rate").1);
    assert_eq!(budget::known("fixture-invalid-rate"), (96_000, true));
    assert_rate(SHARED, 5.0);
    assert_eq!(budget::known(SHARED), (64_000, true));
    assert_protected_floor();
    assert_eq!(tracker.last_cost(), 2.0);
    assert_eq!(tracker.cumulative_cost(), 2.0);
    tracker.record(usage, SHARED, Tier::OffPeak);
    assert_eq!(tracker.last_cost(), 5.0);
    assert_eq!(tracker.cumulative_cost(), 7.0);

    // Clones share publication, and reads return owned values.
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            barrier.wait();
            for _ in 0..64 {
                let rows = reader.rows();
                assert!(matches!(rows.len(), 1 | 6));
                for row in rows.iter().take(1) {
                    let models = reader.snapshot().models;
                    assert_eq!(row.id, SHARED);
                    assert_eq!(models.first().unwrap().id, SHARED);
                    assert!(matches!(models.len(), 1 | 6));
                }
            }
        });
        barrier.wait();
        for _ in 0..64 {
            assert!(catalogue.install(snapshot(vec![model(SHARED, 64_000, 5.0)])));
        }
        worker.join().unwrap();
    });

    let no_context = snapshot(vec![model(SHARED, 0, 8.0)]);
    assert!(independently_constructed.install(no_context.clone()));
    assert_eq!(reader.snapshot(), no_context);
    assert_rate(SHARED, 8.0);
    assert_eq!(budget::known(SHARED), (0, false));
    assert_eq!(budget::limit(SHARED), budget::DEFAULT);

    assert!(catalogue.install(a));
    let only_protected = snapshot(PROTECTED.map(|id| model(id, 1, 99.0)).to_vec());
    assert!(catalogue.install(only_protected.clone()));
    assert_eq!(reader.snapshot(), only_protected);
    assert_eq!(reader.rows(), only_protected.rows());
    assert_unknown(SHARED);
    assert_unknown(REMOVED);
    assert_protected_floor();

    let root = TempRoot::new("catalogue-lifecycle");
    let cache_path = root.path.join("opencode-catalog.json");
    let blocked_parent = root.path.join("regular-file");
    std::fs::write(&blocked_parent, b"parent is a file").unwrap();
    let blocked_cache = blocked_parent.join("opencode-catalog.json");
    let server = MockHttp::start(vec![
        json_reply(200, response("fixture-from-http", 48_000, 3)),
        json_reply(403, "{}"),
        json_reply(200, "{broken"),
        Reply::Truncated { status: 200, prefix: b"{".to_vec(), missing: 32 },
        json_reply(200, response("fixture-after-disk-error", 52_000, 4)),
        json_reply(200, response("fixture-without-cache", 72_000, 6)),
        json_reply(200, response("fixture-concurrent-a", 80_000, 10)),
        json_reply(200, response("fixture-concurrent-b", 84_000, 12)),
    ]);
    let client = CatalogClient::with_options(
        Url::parse(&format!("http://{}/inference/go/v1/", server.addr)).unwrap(),
        TransportClient::new(HeaderMap::new(), false).unwrap(),
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(
        catalogue.refresh(&client, "fixture-key", Some(&cache_path)).await.unwrap(),
        1,
    );
    let good = reader.snapshot();
    assert_eq!(good.models.len(), 1);
    assert_eq!(good.models[0].id, "fixture-from-http");
    assert_eq!(reader.rows(), good.rows());
    assert_rate("fixture-from-http", 3.0);
    assert_eq!(budget::known("fixture-from-http"), (48_000, true));
    assert_eq!(load_cached(&cache_path), Some(good.clone()));
    let good_cache = std::fs::read(&cache_path).unwrap();

    for _ in 0..3 {
        assert!(catalogue.refresh(&client, "fixture-key", Some(&cache_path)).await.is_err());
        assert_eq!(reader.snapshot(), good);
        assert_eq!(reader.rows(), good.rows());
        assert_rate("fixture-from-http", 3.0);
        assert_eq!(budget::known("fixture-from-http"), (48_000, true));
        assert_eq!(std::fs::read(&cache_path).unwrap(), good_cache);
    }

    assert_eq!(
        catalogue.refresh(&client, "fixture-key", Some(&blocked_cache)).await.unwrap(),
        1,
    );
    assert_eq!(reader.rows()[0].id, "fixture-after-disk-error");
    assert_eq!(reader.snapshot().models[0].id, "fixture-after-disk-error");
    assert_unknown("fixture-from-http");
    assert_rate("fixture-after-disk-error", 4.0);
    assert_eq!(budget::known("fixture-after-disk-error"), (52_000, true));
    assert_eq!(std::fs::read(&blocked_parent).unwrap(), b"parent is a file");

    assert_eq!(catalogue.refresh(&client, "fixture-key", None).await.unwrap(), 1);
    assert_eq!(reader.rows()[0].id, "fixture-without-cache");
    assert_unknown("fixture-after-disk-error");
    assert_rate("fixture-without-cache", 6.0);
    assert_eq!(budget::known("fixture-without-cache"), (72_000, true));
    assert_eq!(std::fs::read(&cache_path).unwrap(), good_cache);
    let (first, second) = tokio::join!(
        catalogue.refresh(&client, "fixture-key", Some(&cache_path)),
        independently_constructed.refresh(&client, "fixture-key", Some(&cache_path)),
    );
    assert_eq!(first.unwrap(), 1);
    assert_eq!(second.unwrap(), 1);
    let published = reader.snapshot();
    assert_eq!(load_cached(&cache_path), Some(published.clone()));
    let model = &published.models[0];
    assert!(matches!(model.id.as_str(), "fixture-concurrent-a" | "fixture-concurrent-b"));
    assert_rate(&model.id, model.input_per_mtok);
    assert_eq!(budget::known(&model.id), (model.context, true));
    let removed = if model.id == "fixture-concurrent-a" {
        "fixture-concurrent-b"
    } else {
        "fixture-concurrent-a"
    };
    assert_unknown(removed);
    assert_eq!(server.requests.lock().unwrap().len(), 8);
}

fn json_reply(status: u16, body: impl Into<String>) -> Reply {
    Reply::Json { status, body: body.into() }
}

fn response(id: &str, context: i64, input: u64) -> String {
    serde_json::json!({
        "data": [{
            "id": id,
            "name": id,
            "type": "chat",
            "api": {"chat-completions": {}},
            "limit": {"context": context},
            "cost": {"text": {
                "input": {"price": input, "cache": {"read": 1}},
                "output": {"price": 7}
            }}
        }]
    })
    .to_string()
}
```

- [x] **步骤 2　运行红灯**

运行 `cargo test -p arbitrate-llm --locked --test opencatalog_lifecycle`。预期编译报 `arbitrate_llm::opencatalog::Catalogue` 尚未导出。

- [x] **步骤 3　实现单发布者**

在 `crates/arbitrate-llm/src/opencatalog.rs` 加入以下模块声明与导出。

```rust
mod catalogue;
pub use catalogue::Catalogue;
```

创建 `crates/arbitrate-llm/src/opencatalog/catalogue.rs`。

```rust
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use arbitrate_core::{budget, pricing};

use super::{CatalogClient, CatalogError, Row, Snapshot, embedded, save_cached};

/// One catalogue publisher per process. Share it by cloning the handle.
#[derive(Clone)]
pub struct Catalogue {
    inner: Arc<CatalogueInner>,
}

struct CatalogueInner {
    publish: Mutex<()>,
    snapshot: RwLock<Snapshot>,
}

static CATALOGUE: LazyLock<Arc<CatalogueInner>> = LazyLock::new(|| {
    Arc::new(CatalogueInner {
        publish: Mutex::new(()),
        snapshot: RwLock::new(embedded()),
    })
});

impl Default for Catalogue {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalogue {
    /// Access the process catalogue, initially seeded from embedded model data.
    pub fn new() -> Self {
        Self {
            inner: Arc::clone(&CATALOGUE),
        }
    }

    /// Replace the current snapshot and overrides when the snapshot has models.
    pub fn install(&self, snapshot: Snapshot) -> bool {
        self.publish(snapshot, None)
    }

    pub fn rows(&self) -> Vec<Row> {
        self.inner.snapshot.read().unwrap().rows()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot.read().unwrap().clone()
    }

    /// Fetch before publishing. Persist successful refreshes when a path is supplied.
    pub async fn refresh(
        &self,
        client: &CatalogClient,
        api_key: &str,
        cache_path: Option<&Path>,
    ) -> Result<usize, CatalogError> {
        let snapshot = client.fetch(api_key).await?;
        let count = snapshot.models.len();
        let catalogue = self.clone();
        let path = cache_path.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            catalogue.publish(snapshot, path.as_deref());
            count
        })
        .await
        .map_err(CatalogError::BackgroundTask)
    }

    fn publish(&self, snapshot: Snapshot, cache_path: Option<&Path>) -> bool {
        if snapshot.models.is_empty() {
            return false;
        }

        let mut rates = BTreeMap::new();
        let mut limits = BTreeMap::new();
        for model in &snapshot.models {
            if model.id.is_empty()
                || matches!(
                    model.id.as_str(),
                    pricing::MODEL_V41_FLASH | pricing::MODEL_V4_PRO | pricing::MODEL_GLM_53
                )
            {
                continue;
            }
            if [model.input_per_mtok, model.hit_per_mtok, model.output_per_mtok]
                .into_iter()
                .all(f64::is_finite)
            {
                rates.insert(
                    model.id.clone(),
                    pricing::ModelPricing {
                        input_miss_per_mtok: model.input_per_mtok,
                        input_hit_per_mtok: model.hit_per_mtok,
                        output_per_mtok: model.output_per_mtok,
                        // set_model_rates forces flat pricing for every accepted card.
                        no_off_peak_discount: false,
                    },
                );
            }
            if model.context > 0 {
                limits.insert(model.id.clone(), model.context);
            }
        }
        let cached = cache_path.map(|path| (path, snapshot.clone()));

        let _publish = self.inner.publish.lock().unwrap();
        {
            let mut current = self.inner.snapshot.write().unwrap();
            pricing::set_model_rates(rates);
            budget::set_limits(limits);
            *current = snapshot;
        }
        // The snapshot guard has been released. Keep the publisher ordered through
        // the cache write while allowing rows/snapshot readers to continue.
        if let Some((path, snapshot)) = cached {
            let _ = save_cached(path, &snapshot);
        }
        true
    }
}
```

- [x] **步骤 4　运行绿灯并复核影响范围**

```sh
cargo fmt --all
cargo fmt --check --all
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test -p arbitrate-llm --locked
cargo test -p arbitrate-core --locked
git diff --check
```

预期生命周期用例与 core、llm 原有回归通过。

- [x] **步骤 5　提交**

```sh
git add -- crates/arbitrate-llm/src/opencatalog.rs crates/arbitrate-llm/src/opencatalog/catalogue.rs crates/arbitrate-llm/tests/opencatalog_lifecycle.rs
git commit -m "feat(llm): 安装并刷新运行时模型目录"
```

### Task 6 签收与归档

**文件**　`docs/superpowers/plans/2026-12-02-m1-plan8-opencatalog-batch-f.md`、`docs/m1-provider-contract.md`、`docs/archive/m1-opencatalog-batch-f/2026-12-02-m1-plan8-opencatalog-batch-f.md`。

- [x] **核对覆盖范围并冻结实现 SHA。** 以下命令在同一个 shell 会话执行。允许未跟踪的本计划，其他待评审代码必须纳入当前实现提交。重新打开 shell 时从验收记录恢复变量。

```sh
set -e
BASE=00fd800be0cab496485039caa4b1ae09b5cb0f0f
FEATURE_BRANCH=feat/m1-opencatalog-batch-f
PLAN_PATH=docs/superpowers/plans/2026-12-02-m1-plan8-opencatalog-batch-f.md
test "$(git branch --show-current)" = "$FEATURE_BRANCH"
git diff --quiet
git diff --cached --quiet
test -z "$(git ls-files --others --exclude-standard -- . ":(exclude,top)$PLAN_PATH")"
IMPLEMENTATION_SHA=$(git rev-parse HEAD)
git merge-base --is-ancestor "$BASE" "$IMPLEMENTATION_SHA"
git diff --check "$BASE" "$IMPLEMENTATION_SHA"
git diff --exit-code "$BASE" "$IMPLEMENTATION_SHA" -- Cargo.lock assets ':(glob)**/Cargo.toml'
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
git diff --quiet
git diff --cached --quiet
printf '%s\n' "$IMPLEMENTATION_SHA"
```

记录实际 Rust 版本、目标、通过/失败/忽略数。在 diff 中确认 core 的修改限于两张编译表的只读访问，全工作区测试包含依赖图、四 Provider 回归、锁定成本与目录生命周期。预期已有两个显式生成器测试可忽略。

- [x] **推送已验证提交并等待三平台原生 CI。**

```sh
test "$(git branch --show-current)" = "$FEATURE_BRANCH"
test "$(git rev-parse HEAD)" = "$IMPLEMENTATION_SHA"
git diff --quiet
git diff --cached --quiet
test -z "$(git ls-files --others --exclude-standard -- . ":(exclude,top)$PLAN_PATH")"
git push origin "$IMPLEMENTATION_SHA:refs/heads/$FEATURE_BRANCH"
gh run list --repo bluetoblack9/JueHArbitrate --workflow ci.yml --event push --commit "$IMPLEMENTATION_SHA" --json databaseId,headSha,status,conclusion,url --jq '.[] | {databaseId,headSha,status,conclusion,url}'
```

按实现 SHA 重查直至 run 出现，记录其数字 ID 为 `RUN_ID`。新实现提交须重跑本地门禁并查询新 SHA。

```sh
gh run watch "$RUN_ID" --repo bluetoblack9/JueHArbitrate --exit-status
gh run view "$RUN_ID" --repo bluetoblack9/JueHArbitrate --json headSha,jobs --jq '{headSha,jobs:[.jobs[] | {name,status,conclusion,url,steps:[.steps[] | {name,conclusion}]}]}'
```

同一 SHA 的 Linux、macOS、Windows 原生 job 全部成功后才进入归档。Linux 核对依赖审计与 musl，Windows 核对原生构建及缓存替换测试。

- [x] **回写验收与偏差。** 在 `docs/m1-provider-contract.md` 追加「M1.3 批 F OpenCode 目录验收」，登记基线、实现 SHA、测试统计、三平台 job 链接与以下证据。勾选当前计划已完成的步骤并生成归档快照。PR 检查与合并证据保留在对应 PR。

| 检查项 | 应记录的证据 |
| --- | --- |
| HTTP 请求与错误 | 单次 keyed GET、产品 UA、5 秒默认超时、成功体严格大小预算和错误前缀脱敏 |
| 归并与时间 | 过滤、倍率、重复 id 的既定取舍、标签宽度、时间边界、内置快照只读编译表 |
| 缓存 | Rust 私有时间格式、同目录独占临时文件替换、损坏或写失败、禁用开关、并发写排程 |
| 生效与回落 | 保护集、空快照保留、非空快照清除旧覆盖、锁定成本不变、抓取失败保留内存与缓存 |
| 阶段边界 | M2/M3 接线仍按阶段规格推进。真实网关计费资格与工具端点实测按 M1.4 手动门控记录 |

登记与固定参照的行为差异，包括保护集补全、严格成功体上限、脱敏诊断、Unix 秒自有缓存、拒绝未来时间、真正静态的编译表读取和单进程发布者。按代码和测试登记其余边界变化。

```sh
test "$(git rev-parse HEAD)" = "$IMPLEMENTATION_SHA"
ARCHIVE_PATH=docs/archive/m1-opencatalog-batch-f/2026-12-02-m1-plan8-opencatalog-batch-f.md
mkdir -p docs/archive/m1-opencatalog-batch-f
cp "$PLAN_PATH" "$ARCHIVE_PATH"
cmp "$PLAN_PATH" "$ARCHIVE_PATH"
git add -- docs/m1-provider-contract.md "$PLAN_PATH" "$ARCHIVE_PATH"
git diff --cached --check
git commit -m "docs(llm): 归档 OpenCode 目录与三平台验收"
git push -u origin "$FEATURE_BRANCH"
```

- [ ] **按项目流程发起 PR。** PR 目标为 `main`，正文包含实现 SHA、可点击的归档和 CI 链接。核对当前 PR head 的检查与评审，通过后以 merge commit 保留实现 SHA。合并后切回本地 `main`，用 `git pull --ff-only origin main` 同步，核对功能分支已被纳入再用 `git branch -d feat/m1-opencatalog-batch-f` 清理。下一阶段为 M1.4，汇总 M1.0 至 M1.3 验收证据并列出手工门控项。[项目 GitHub 集成流程](../../../AGENTS.md)

## 验收记录

- **基线提交（`BASE`）**：`00fd800be0cab496485039caa4b1ae09b5cb0f0f`（PR #7 合并提交）
- **功能分支**：`feat/m1-opencatalog-batch-f`
- **实现提交（`IMPLEMENTATION_SHA`）**：`5552f374dff178adef152173b42a107005784339`（初版实现提交 `29eee5c054a982cf14d8d2be91cd7bf687fa382c` + PR #8 评审修复 `5552f37`）
  - `47aa7a8` `feat(llm): 定义 OpenCode 目录快照和内置基线`
  - `513ccd8` `feat(llm): 解析 OpenCode Go 模型目录`
  - `49f6bf6` `feat(llm): 鉴权获取 OpenCode Go 模型目录`
  - `f8038bf` `feat(llm): 添加 OpenCode 目录磁盘缓存和开关`
  - `29eee5c` `feat(llm): 安装并刷新运行时模型目录`
  - `5552f37` `fix(llm): 补强目录错误脱敏与缓存浮点往返精度`
- **本机验证（`aarch64-apple-darwin` / Rust `1.90.0 (1159e78c4 2025-09-14)`）**：
  - `git diff --exit-code 00fd800be0cab496485039caa4b1ae09b5cb0f0f 5552f374dff178adef152173b42a107005784339 -- Cargo.lock assets` 通过（零差异）；`crates/arbitrate-llm/Cargo.toml` 仅为已有直接依赖 `serde_json` 增开 `float_roundtrip` 特性（不引入新 crate，不改动 `Cargo.lock`）
  - `git diff --stat 00fd800be0cab496485039caa4b1ae09b5cb0f0f 5552f374dff178adef152173b42a107005784339 -- crates/arbitrate-core` 仅涉及 `budget.rs` 与 `pricing.rs` 编译表只读访问（+14/-11）
  - `cargo fmt --check --all`、`cargo clippy --workspace --locked -- -D warnings`、`cargo clippy -p arbitrate-llm --all-targets --locked -- -D warnings`、`cargo build --workspace --locked` 全部通过
  - `cargo test --workspace --locked`：68 个测试套件共 478 passed、0 failed、2 ignored（既有显式 fixture/Han 生成器测试）；其中 `arbitrate-llm` 共 79 passed（含批 F 新增 23 项）
- **三平台原生 CI（[Run 46842485626](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626)，`headSha = 5552f374dff178adef152173b42a107005784339`；同提交 PR CI [Run 46842495552](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842495552) 三平台一次通过）**：
  - `test (ubuntu-latest)`：`completed / success`（含 `cargo-deny` 依赖审计与 `musl` 检查；首轮因既有 `anthropic_error_event_is_terminal_and_redacted` 断连时序偶发失败，单跑复验通过）— [Linux 复跑](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143329102959) · [Linux 首轮日志](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143326334034)
  - `test (macos-latest)`：`completed / success` — [macOS job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143329105225)
  - `test (windows-latest)`：`completed / success`（含 `Windows build` 与并发缓存替换测试）— [Windows job](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46842485626/job/143329106877)
- **契约与归档**：已回写 [M1 Provider 契约与验收](../../m1-provider-contract.md) 并生成逐字节一致的归档副本 `docs/archive/m1-opencatalog-batch-f/2026-12-02-m1-plan8-opencatalog-batch-f.md`。
