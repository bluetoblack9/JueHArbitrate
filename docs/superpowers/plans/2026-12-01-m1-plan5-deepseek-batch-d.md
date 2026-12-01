# M1.1 DeepSeek 批 D 工具 API 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 DeepSeek 客户端交付 FIM、独立 Search、ASR 和 TTS 四个非流式端点。

**Architecture:** 四个模块分别定义请求验证、wire 编码与响应映射，复用 `Client` 的 URL、认证、超时、取消和端点重试。FIM、Search 和 ASR 按 JSON 解码成功响应，TTS 读取完整的原始音频字节。测试从公开方法接入本机回环服务。

**Tech Stack:** Rust 1.90.0、edition 2024、Serde、reqwest 0.12.28 multipart、Tokio watch、Rust 回环 fixture。

## 全局约束

- 基线 `ce3d57fe11c683261971580e9254307ed81836fe`（PR #4），目标功能分支 `feat/m1-deepseek-batch-d`。阶段规格为工作区父目录 `plans/m1-providers.md` 批 D 四行，仓库内已有接口与验收见 [Provider 契约](../../m1-provider-contract.md)。
- `UPSTREAM-REFERENCE.txt` 指定的 `cb27b90d2979f5f840526100b28ade586d034df9` 只作静态溯源。构建和测试全部使用 Rust。合成凭据和回环脚本用于自动验证，真实凭据与在线冒烟留到 M1.4 手动执行，永不进入 CI。
- DeepSeek 的工作区 crate 边仅指向 core。复用现有 reqwest 和 multipart feature，保持 Cargo.toml、Cargo.lock、冻结资产的原始字节。构建、测试和 Clippy 保留 `--locked`。
- FIM 由 M2 edit 消费，Search 由 M2 websearch 消费，语音由 M5 消费。批 D 提供输入限制和成功结果。FIM 使用 core 的 `Usage`。调用方按成功结果使用现有 core 定价函数，Search 传成功次数、ASR 将 `duration_ms` 除以 1000.0 后交给 `asr_cost`、TTS 使用 `tts_billable_chars`。本批的测试不推断真实账单。
- 对每个公开入口保留借用输入和同样的 `&mut watch::Receiver<bool>` 取消参数。先验证并准备请求，再由已有 `Client::retry` 包裹发送和读完响应的全过程。沿用 500 ms 退避、最多两次 HTTP、取消返回裸 `Error::Cancelled`。完整的 429/5xx、传输错误、JSON 解码错误可重试，TTS 的空 2xx 作为响应无效也共用同一重试预算。完整的其他 4xx 直接保留 API 错误。采用批 A/C 的完整读 body 后再判断 HTTP 状态的顺序。
- JSON 在重试外编码一次，每次借其字节建立请求 body。ASR 每次以相同原始字节构造表单，multipart boundary 可以变化。四个端点沿用注入 base 的路径前缀、Bearer 认证、禁止自动重试及重定向的既有客户端设置。
- 每个任务先增加定向用例并观察 RED。新增公开符号可先用最小签名脚手架返回 `Error::RequestConfig("pending implementation".into())`，确认随后是行为断言失败。完成实现后移除脚手架，观察 GREEN，再格式化和提交。并行任务各管自己的模块和测试，`lib.rs` 由主模型按任务依次注册并暂存。

## 文件分工

| 任务 | 实现 | Rust 测试 |
| --- | --- | --- |
| 1. FIM | 新建 `crates/arbitrate-deepseek/src/fim.rs`，修改同 crate 的 `src/lib.rs`、`src/wire.rs` | 新建 `crates/arbitrate-deepseek/tests/fim.rs` |
| 2. Search | 新建 `crates/arbitrate-deepseek/src/search.rs`，修改同 crate 的 `src/lib.rs` | 新建 `crates/arbitrate-deepseek/tests/search.rs` |
| 3. ASR | 新建 `crates/arbitrate-deepseek/src/asr.rs`，修改同 crate 的 `src/lib.rs` | 新建 `crates/arbitrate-deepseek/tests/asr.rs`；WAV 定向单测可放同模块 |
| 4. TTS | 新建 `crates/arbitrate-deepseek/src/tts.rs`，修改同 crate 的 `src/lib.rs`、`src/client.rs`、`src/error.rs`、`src/retry.rs` | 新建 `crates/arbitrate-deepseek/tests/tts.rs`，复跑既有 Han 单测 |

### 回环测试模板

各集成测试复用 `tests/support/mock_http.rs`。请求记录使用 `Recorded.raw_body`，脚本队列耗尽后 listener 仍记录额外请求。每例显式保留未取消的 watch sender，测试退避时注入 sleeper，不依赖实等 500 ms。

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use arbitrate_deepseek::Client;
use mock_http::{MockHttp, Reply};
use std::time::Duration;

fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        std::future::ready(())
    })
}

fn json(status: u16, body: &str) -> Reply {
    Reply::Json {
        status,
        body: body.into(),
    }
}
```

### 任务 1　FIM 补全

**接口**：crate 根重导出 `FimRequest`、`FimChoice` 和 `FimResponse`。公开方法 `Client::fim(&self, request: &FimRequest, cancel: &mut watch::Receiver<bool>) -> Result<FimResponse, Error>`。使用 `wire::MODEL_V41_FLASH`，只扩大 `wire::InboundUsage` 可见性至 `pub(crate)`，复用它到 core `Usage` 的映射。

- [x] **写成功与重试红测。** 在 `tests/fim.rs` 引入公共回环模板。用 `503 → 200` 验证路径和 body 重试一致、请求副本不变、响应 choice 和 usage 字段齐全。关键用例如下。

```rust
use arbitrate_deepseek::FimRequest;
use tokio::sync::watch;

#[tokio::test]
async fn fim_retries_identical_legacy_completion_payload() {
    let server = MockHttp::start(vec![
        json(503, "busy"),
        json(
            200,
            r#"{"id":"cmpl-fixture","object":"text_completion","choices":[{"index":1,"text":"fill","finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":2,"total_tokens":11,"prompt_cache_hit_tokens":5,"prompt_cache_miss_tokens":4}}"#,
        ),
    ]);
    let request = FimRequest {
        prompt: "prefix".into(),
        suffix: "suffix".into(),
        max_tokens: 64,
        temperature: Some(0.0),
        stop: vec!["END".into()],
        ..FimRequest::default()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let response = client(&server).fim(&request, &mut cancel).await.unwrap();
    assert_eq!(response.id, "cmpl-fixture");
    assert_eq!(response.object, "text_completion");
    assert_eq!(response.choices[0].index, 1);
    assert_eq!(response.choices[0].text, "fill");
    assert_eq!(response.choices[0].finish_reason, "stop");
    assert_eq!(
        response.usage,
        arbitrate_core::types::Usage {
            prompt_tokens: 9,
            completion_tokens: 2,
            total_tokens: 11,
            prompt_cache_hit_tokens: 5,
            prompt_cache_miss_tokens: 4,
        }
    );
    assert!(request.model.is_empty());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for sent in requests.iter() {
        assert_eq!(
            (sent.method.as_str(), sent.path.as_str()),
            ("POST", "/proxy/beta/completions")
        );
        assert_eq!(sent.raw_body, br#"{"model":"deepseek-flash","prompt":"prefix","suffix":"suffix","max_tokens":64,"temperature":0.0,"stop":["END"]}"#);
    }
}
```

- [x] **写缺省与负例红测。** 模型 `custom-model`、正文 `" "` 和其余字段缺省时，精确请求为 `{"model":"custom-model","prompt":" "}`。`{"choices":[{"text":"fill"}],"usage":{"prompt_tokens":null}}` 产生 index 0、空结束原因和缺省 Usage。空 prompt 返回 `Error::RequestConfig`，NaN 与无穷 temperature 返回 `Error::Encode(EncodeError::NonFinite("temperature"))`，均断言零请求。以 `401 {"error":{"type":"auth","code":"bad","message":"unauthorized"}}` 断言一次请求及状态 401 的 `Error::Api`。以 `{"choices":[["fill"]]}` 两次断言末次 `Error::Decode` 包在 `Error::Exhausted { attempts: 2, .. }` 内。
- [x] **运行 RED。** `cargo test -p arbitrate-deepseek --locked --test fim`。预期新接口缺失或最小脚手架使成功用例失败，记录失败的断言。
- [x] **实现。** 在 `src/fim.rs` 定义以下出入站结构。请求公开并保持默认空模型，出站投影在局部选择默认模型。响应 choice 的 index 为有符号 `i64`。出站的 FIM 字段集中在一个结构。

```rust
use arbitrate_core::types::Usage;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::Error;
use crate::client::{Client, decode_success};
use crate::wire::{EncodeError, InboundUsage, MODEL_V41_FLASH, WireObject};

const ENDPOINT_FIM: &str = "/beta/completions";

#[derive(Debug, Clone, Default)]
pub struct FimRequest {
    pub model: String,
    pub prompt: String,
    pub suffix: String,
    pub max_tokens: i64,
    pub temperature: Option<f64>,
    pub stop: Vec<String>,
}

#[derive(Debug, Default)]
pub struct FimChoice {
    pub index: i64,
    pub text: String,
    pub finish_reason: String,
}

#[derive(Debug, Default)]
pub struct FimResponse {
    pub id: String,
    pub object: String,
    pub choices: Vec<FimChoice>,
    pub usage: Usage,
}

#[derive(Serialize)]
struct OutboundFim<'a> {
    model: &'a str,
    prompt: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    suffix: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    stop: &'a [String],
}

#[derive(Deserialize)]
struct InboundFim {
    id: Option<String>,
    object: Option<String>,
    choices: Option<Vec<WireObject<InboundChoice>>>,
    usage: Option<WireObject<InboundUsage>>,
}

#[derive(Deserialize)]
struct InboundChoice {
    index: Option<i64>,
    text: Option<String>,
    finish_reason: Option<String>,
}

fn decode_fim(body: &[u8]) -> Result<FimResponse, serde_json::Error> {
    let WireObject(response): WireObject<InboundFim> = serde_json::from_slice(body)?;
    Ok(FimResponse {
        id: response.id.unwrap_or_default(),
        object: response.object.unwrap_or_default(),
        choices: response
            .choices
            .unwrap_or_default()
            .into_iter()
            .map(|WireObject(choice)| FimChoice {
                index: choice.index.unwrap_or_default(),
                text: choice.text.unwrap_or_default(),
                finish_reason: choice.finish_reason.unwrap_or_default(),
            })
            .collect(),
        usage: response
            .usage
            .map(|WireObject(usage)| usage.into())
            .unwrap_or_default(),
    })
}

impl Client {
    pub async fn fim(
        &self,
        request: &FimRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<FimResponse, Error> {
        if request.prompt.is_empty() {
            return Err(Error::RequestConfig(
                "fim requires a non-empty prompt".into(),
            ));
        }
        if request.temperature.is_some_and(|value| !value.is_finite()) {
            return Err(Error::Encode(EncodeError::NonFinite("temperature")));
        }
        let model = if request.model.is_empty() {
            MODEL_V41_FLASH
        } else {
            &request.model
        };
        let outbound = OutboundFim {
            model,
            prompt: &request.prompt,
            suffix: &request.suffix,
            max_tokens: (request.max_tokens != 0).then_some(request.max_tokens),
            temperature: request.temperature,
            stop: &request.stop,
        };
        let body = serde_json::to_vec(&outbound)
            .map_err(|error| Error::Encode(EncodeError::Json(error)))?;
        self.retry(cancel, || async {
            let response = self
                .send_json_once(ENDPOINT_FIM, body.clone().into())
                .await?;
            decode_success(response, decode_fim).await
        })
        .await
    }
}
```

  在 `src/lib.rs` 加入 `mod fim;` 和 `pub use fim::{FimChoice, FimRequest, FimResponse};`。在 `src/wire.rs` 把 `struct InboundUsage` 改为 `pub(crate) struct InboundUsage`，保留字段封装。JSON 不增加 `stream` 或 `messages`。

- [x] **验证与提交。** 依次运行 `cargo fmt --all`、`cargo fmt --check --all`、`cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings`、`cargo test -p arbitrate-deepseek --locked --test fim --test wire --test chat`。预期通过，暂存本任务三个实现文件和一个测试文件后提交 `feat(deepseek): 支持 FIM 补全`。

### 任务 2　独立 Search

**接口**：crate 根重导出 `SearchRequest`、`SearchResult`、`SearchResponse`、`SEARCH_QUERY_MAX_CHARS`、`SEARCH_COUNT_MAX`。公开方法 `Client::search(&self, request: &SearchRequest, cancel: &mut watch::Receiver<bool>) -> Result<SearchResponse, Error>`。

- [x] **写请求及响应红测。** 查询 `site:fixture.invalid "锈"`、count 2，`429 → 200`，校验请求精确字节和响应。响应 fixture 含服务端误发的 `content`，客户端按契约令公开字段为空。最小可执行用例如下。

```rust
use arbitrate_deepseek::SearchRequest;
use tokio::sync::watch;

#[tokio::test]
async fn search_uses_standalone_wire_and_preserves_ranked_fields() {
    let server = MockHttp::start(vec![
        json(429, "busy"),
        json(
            200,
            r#"{"results":[{"rerank_score":0.75,"title":"Result","url":"https://fixture.invalid/a","snippet":"short","summary":"long","content":"ignored","site_name":"Fixture","site_icon":null,"date":"2026-11-01T00:00:00Z","authority":4},{"title":"Unknown","authority":-1,"date":null}]}"#,
        ),
    ]);
    let (_tx, mut cancel) = watch::channel(false);
    let response = client(&server)
        .search(
            &SearchRequest {
                query: "site:fixture.invalid \"锈\"".into(),
                count: 2,
            },
            &mut cancel,
        )
        .await
        .unwrap();

    let hit = &response.results[0];
    assert_eq!(hit.rerank_score, 0.75);
    assert_eq!(hit.title, "Result");
    assert_eq!(hit.url, "https://fixture.invalid/a");
    assert_eq!(hit.snippet, "short");
    assert_eq!(hit.summary, "long");
    assert!(hit.content.is_empty());
    assert_eq!(hit.site_name.as_deref(), Some("Fixture"));
    assert!(hit.site_icon.is_none());
    assert_eq!(hit.date.as_deref(), Some("2026-11-01T00:00:00Z"));
    assert_eq!(hit.authority, 4);
    assert_eq!(response.results[1].authority, -1);
    assert!(response.results[1].date.is_none());

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for sent in requests.iter() {
        assert_eq!(
            (sent.method.as_str(), sent.path.as_str()),
            ("POST", "/proxy/v1/tools/search")
        );
        assert_eq!(
            sent.raw_body,
            r#"{"query":"site:fixture.invalid \"锈\"","count":2}"#.as_bytes()
        );
    }
}
```

- [x] **写边界和取消红测。** 用 `("锈🦀".repeat(64), 50)` 验证恰好 128 个 Unicode 标量可发送；追加 `"a"` 得 129 个，空查询、count -1 与 51 均报 `Error::RequestConfig` 且零请求。分别发送 count 1、0、50，检查 0 省略 `count`、其余透传。查询 `" "` 原样发送，Rust 层按标量数校验。静态参考的注释提到空白限制，实际客户端只检查字符数，由服务端判定纯空白查询。以 `{}`、`{"results":null}`、`{"results":[]}` 三种完整 2xx 响应断言空 `Vec`，用 `{"results":[[]]}` 验证错误形态按 Decode 进入重试。完整 400 只发送一次。退避取消覆盖公共模板的即时 sleeper。注入 sleeper 先断言 500 ms 并发出通知，再保持 Pending。收到通知后先确认唯一的首个请求，再取消并核对裸 `Error::Cancelled` 和最终请求数。fixture 的 Accept、Content-Type 和 Bearer 各断言一个匹配头，URL 无额外查询参数。
```rust
#[tokio::test]
async fn search_cancels_before_the_second_attempt() {
    use arbitrate_deepseek::Error;
    use tokio::sync::mpsc;

    let server = MockHttp::start(vec![json(503, "busy"), json(200, "{}")]);
    let (entered, mut delay_started) = mpsc::unbounded_channel();
    let client = client(&server).with_sleeper(move |delay| {
        assert_eq!(delay, Duration::from_millis(500));
        entered.send(()).unwrap();
        std::future::pending()
    });
    let (sender, mut cancel) = watch::channel(false);
    let task = tokio::spawn(async move {
        client
            .search(
                &SearchRequest {
                    query: "锈".into(),
                    count: 0,
                },
                &mut cancel,
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), delay_started.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    sender.send(true).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
```

- [x] **写 Search 日期红测。** 合法日期原样保留，缺省和 null 都返回 None。非法日期按错误响应处理，覆盖一次重试成功和两次解码失败耗尽。

```rust
#[tokio::test]
async fn search_keeps_valid_dates_and_absent_dates() {
    let date = "2024-02-29T07:01:02.125+05:30";
    let response = serde_json::json!({
        "results": [{"date": date}, {"date": null}, {}]
    });
    let server = MockHttp::start(vec![json(200, &response.to_string())]);
    let (_sender, mut cancel) = watch::channel(false);
    let result = client(&server)
        .search(
            &SearchRequest {
                query: "锈".into(),
                count: 0,
            },
            &mut cancel,
        )
        .await
        .unwrap();
    let dates: Vec<_> = result
        .results
        .iter()
        .map(|hit| hit.date.as_deref())
        .collect();
    assert_eq!(dates, [Some(date), None, None]);
}

#[tokio::test]
async fn search_invalid_dates_use_the_decode_retry_budget() {
    use arbitrate_deepseek::Error;
    let request = SearchRequest {
        query: "锈".into(),
        count: 0,
    };
    let (_sender, mut cancel) = watch::channel(false);
    for invalid in [
        serde_json::json!("unknown"),
        serde_json::json!("1900-02-29T00:00:00Z"),
        serde_json::json!("2024-01-01T00:00:00+24:00"),
        serde_json::json!("2024-01-01T00:00:00.Z"),
        serde_json::json!(123),
    ] {
        let body = serde_json::json!({"results": [{"date": invalid}]}).to_string();
        let server = MockHttp::start(vec![json(200, &body), json(200, &body)]);
        let Err(Error::Exhausted {
            attempts: 2,
            source,
        }) = client(&server).search(&request, &mut cancel).await
        else {
            panic!("expected two decode attempts for {body}");
        };
        assert!(matches!(*source, Error::Decode(_)));
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
    let server = MockHttp::start(vec![
        json(200, r#"{"results":[{"date":"unknown"}]}"#),
        json(
            200,
            r#"{"results":[{"date":"2000-02-29t23:59:59.123456789012z"}]}"#,
        ),
    ]);
    let recovered = client(&server).search(&request, &mut cancel).await.unwrap();
    assert_eq!(
        recovered.results[0].date.as_deref(),
        Some("2000-02-29t23:59:59.123456789012z")
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
}
```

- [x] **运行 RED。** `cargo test -p arbitrate-deepseek --locked --test search`。在有最小脚手架的情况下，确认定向用例因缺少真实响应或边界检查失败。
- [x] **实现。** `date: Option<String>` 保留时间戳原文和偏移。解码时按 RFC 3339 的语法和公历日期边界校验，接受可选小数秒及大小写 T/Z，缺省和 null 统一成 None。秒字段允许闰秒表示 `60`，本层不依赖历史闰秒表核实该时刻实际发生闰秒。非法字符串或 JSON 非字符串由 Serde 归为 Decode，参与既有重试。可选站点字段保留空字符串与 None 的区别，排序保持服务端顺序。[RFC 3339 §5.6–5.7](https://www.rfc-editor.org/rfc/rfc3339.html#section-5.6)

```rust
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::Error;
use crate::client::{Client, decode_success};
use crate::wire::{EncodeError, WireObject};

const ENDPOINT_SEARCH: &str = "/v1/tools/search";
pub const SEARCH_QUERY_MAX_CHARS: usize = 128;
pub const SEARCH_COUNT_MAX: i64 = 50;

#[derive(Debug, Clone, Default)]
pub struct SearchRequest {
    pub query: String,
    pub count: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchResult {
    pub rerank_score: f64,
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub summary: String,
    #[serde(skip_deserializing)]
    pub content: String,
    pub site_name: Option<String>,
    pub site_icon: Option<String>,
    #[serde(default, deserialize_with = "deserialize_search_date")]
    pub date: Option<String>,
    pub authority: i64,
}

#[derive(Debug, Default)]
pub struct SearchResponse {
    pub results: Vec<SearchResult>,
}

#[derive(Serialize)]
struct OutboundSearch<'a> {
    query: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<i64>,
}

#[derive(Deserialize)]
struct InboundSearch {
    results: Option<Vec<WireObject<SearchResult>>>,
}

fn deserialize_search_date<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let date = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    if date
        .as_deref()
        .is_some_and(|value| validate_search_timestamp(value.as_bytes()).is_none())
    {
        return Err(serde::de::Error::custom(
            "date must be an RFC 3339 timestamp",
        ));
    }
    Ok(date)
}

fn validate_search_timestamp(bytes: &[u8]) -> Option<()> {
    fn decimal(digits: &[u8]) -> Option<u16> {
        digits.iter().try_fold(0, |value, &digit| match digit {
            b'0'..=b'9' => Some(value * 10 + u16::from(digit - b'0')),
            _ => None,
        })
    }

    let (date_time, suffix) = bytes.split_at_checked(19)?;
    if date_time[4] != b'-'
        || date_time[7] != b'-'
        || !matches!(date_time[10], b'T' | b't')
        || date_time[13] != b':'
        || date_time[16] != b':'
    {
        return None;
    }

    let year = decimal(&date_time[..4])?;
    let month = decimal(&date_time[5..7])?;
    let day = decimal(&date_time[8..10])?;
    let hour = decimal(&date_time[11..13])?;
    let minute = decimal(&date_time[14..16])?;
    let second = decimal(&date_time[17..19])?;

    let leap_year =
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let month_days = match month {
        2 if leap_year => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if !(1..=month_days).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let offset = if let Some(fraction) = suffix.strip_prefix(b".") {
        let digit_count = fraction
            .iter()
            .take_while(|digit| digit.is_ascii_digit())
            .count();
        if digit_count == 0 {
            return None;
        }
        &fraction[digit_count..]
    } else {
        suffix
    };

    match offset {
        [b'Z' | b'z'] => Some(()),
        [b'+' | b'-', _, _, b':', _, _]
            if decimal(&offset[1..3])? <= 23 && decimal(&offset[4..6])? <= 59 =>
        {
            Some(())
        }
        _ => None,
    }
}

fn decode_search(body: &[u8]) -> Result<SearchResponse, serde_json::Error> {
    let WireObject(response): WireObject<InboundSearch> = serde_json::from_slice(body)?;
    Ok(SearchResponse {
        results: response
            .results
            .unwrap_or_default()
            .into_iter()
            .map(|WireObject(result)| result)
            .collect(),
    })
}

impl Client {
    pub async fn search(
        &self,
        request: &SearchRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<SearchResponse, Error> {
        let chars = request.query.chars().count();
        if !(1..=SEARCH_QUERY_MAX_CHARS).contains(&chars) {
            return Err(Error::RequestConfig(format!(
                "search query must be 1..={SEARCH_QUERY_MAX_CHARS} characters, got {chars}"
            )));
        }
        if !(0..=SEARCH_COUNT_MAX).contains(&request.count) {
            return Err(Error::RequestConfig(format!(
                "search count must be 0..={SEARCH_COUNT_MAX}, got {}",
                request.count
            )));
        }
        let outbound = OutboundSearch {
            query: &request.query,
            count: (request.count != 0).then_some(request.count),
        };
        let body = serde_json::to_vec(&outbound)
            .map_err(|error| Error::Encode(EncodeError::Json(error)))?;
        self.retry(cancel, || async {
            let response = self
                .send_json_once(ENDPOINT_SEARCH, body.clone().into())
                .await?;
            decode_success(response, decode_search).await
        })
        .await
    }
}
```

  在 `src/lib.rs` 增加 `mod search;` 和 `pub use search::{SEARCH_COUNT_MAX, SEARCH_QUERY_MAX_CHARS, SearchRequest, SearchResponse, SearchResult};`。只请求 DeepSeek Search 地址，返回 URL 作为数据交给调用方。请求没有 `ori_question`、`localization`、`need_content` 字段。

- [x] **验证与提交。** 依次运行 `cargo fmt --all`、`cargo fmt --check --all`、`cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings`、`cargo test -p arbitrate-deepseek --locked --test search --test http_fixture`，预期通过。暂存 `src/search.rs`、`src/lib.rs` 和 `tests/search.rs` 后提交 `feat(deepseek): 支持独立 Search API`，以上路径均相对于 `crates/arbitrate-deepseek/`。

### 任务 3　ASR 转写

**文件**

- 新建 `crates/arbitrate-deepseek/src/asr.rs`，负责输入验证、multipart 请求和响应类型。
- 修改 `crates/arbitrate-deepseek/src/lib.rs`，注册模块并从 crate 根重导出响应和限制常量。
- 新建 `crates/arbitrate-deepseek/tests/asr.rs`，复用现有回环 HTTP fixture。

**接口**

- 复用 `Client::retry`、`Client::send_multipart_once`、`client::decode_success` 和 `wire::WireObject`。
- 交付 `Client::asr(&self, audio: &[u8], cancel: &mut watch::Receiver<bool>) -> Result<AsrResponse, Error>`, `AsrResponse { request_id: String, text: String, duration_ms: i64 }`, `ASR_MAX_BYTES: usize = 8 << 20`、`ASR_MAX_SECONDS: u64 = 120`。
- 以阶段规格 ASR 行和锁定的 `pkg/deepseek/asr.go` 为静态参考。一次上传完整音频，时长取成功响应的 `duration_ms`，由调用方换算秒后交给定价函数。

- [x] **写 WAV 和回环 HTTP 红测。**

新建 `crates/arbitrate-deepseek/tests/asr.rs`:

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::{future, time::Duration};

use arbitrate_deepseek::{ASR_MAX_BYTES, ASR_MAX_SECONDS, AsrResponse, Client, Error};
use mock_http::{MockHttp, Recorded, Reply};
use tokio::sync::watch;

fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        future::ready(())
    })
}

const WAV_MAGIC: &[u8] = b"RIFF\0\0\0\0WAVE";

fn wave(rate: u32, data_len: usize, declared_data_len: u32) -> Vec<u8> {
    let mut wave = WAV_MAGIC.to_vec();
    wave.extend_from_slice(b"fmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0");
    wave.extend_from_slice(&rate.to_le_bytes());
    wave.extend_from_slice(b"\x02\0\x10\0");
    wave.extend_from_slice(b"LIST\x05\0\0\0INFO!\0");
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&declared_data_len.to_le_bytes());
    wave.resize(wave.len() + data_len, 0xff);
    if !data_len.is_multiple_of(2) && declared_data_len == u32::try_from(data_len).unwrap() {
        wave.push(0);
    }
    let riff_size = u32::try_from(wave.len() - 8).unwrap();
    wave[4..8].copy_from_slice(&riff_size.to_le_bytes());
    wave
}

fn success() -> Reply {
    Reply::Json {
        status: 200,
        body: r#"{"request_id":"asr-fixture","text":"测试","duration_ms":1201}"#.into(),
    }
}

fn assert_audio(request: &Recorded, name: &str, audio: &[u8]) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/v1/tools/asr");
    let header = |key| {
        request
            .headers
            .iter()
            .find(|(name, _)| name == key)
            .unwrap()
            .1
            .as_slice()
    };
    assert_eq!(header("authorization"), b"Bearer fixture-key");
    let boundary = std::str::from_utf8(header("content-type"))
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let start = format!("--{boundary}\r\n");
    let end = format!("\r\n--{boundary}--\r\n");
    let part = request.raw_body.strip_prefix(start.as_bytes()).unwrap();
    let split = part
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap();
    let headers = std::str::from_utf8(&part[..split]).unwrap();
    assert!(headers.lines().any(|line| {
        line == format!("Content-Disposition: form-data; name=\"file\"; filename=\"{name}\"")
    }));
    assert!(
        headers
            .lines()
            .any(|line| { line.eq_ignore_ascii_case("content-type: application/octet-stream") })
    );
    assert_eq!(
        part[split + 4..].strip_suffix(end.as_bytes()).unwrap(),
        audio
    );
}

#[tokio::test]
async fn retries_the_same_single_file_for_both_container_names() {
    let wav = wave(16_000, 4, 4);
    let ogg = b"OggS\x00\xff\r\n";
    for (name, audio) in [("audio.wav", wav.as_slice()), ("audio.ogg", ogg.as_slice())] {
        for first in [
            Reply::Json {
                status: 503,
                body: "busy".into(),
            },
            Reply::Json {
                status: 429,
                body: "{}".into(),
            },
            Reply::Json {
                status: 200,
                body: "[]".into(),
            },
            Reply::Truncated {
                status: 200,
                prefix: b"{".to_vec(),
                missing: 4,
            },
        ] {
            let server = MockHttp::start(vec![first, success()]);
            let (_sender, mut cancel) = watch::channel(false);
            let result = client(&server).asr(audio, &mut cancel).await.unwrap();
            assert_eq!(
                result,
                AsrResponse {
                    request_id: "asr-fixture".into(),
                    text: "测试".into(),
                    duration_ms: 1201
                }
            );
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            for request in requests.iter() {
                assert_audio(request, name, audio);
            }
        }
    }
}

#[tokio::test]
async fn enforces_byte_and_exact_duration_limits_before_sending() {
    assert_eq!(ASR_MAX_BYTES, 8 * 1024 * 1024);
    assert_eq!(ASR_MAX_SECONDS, 120);
    let server = MockHttp::start(vec![]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    let mut giant = vec![0; ASR_MAX_BYTES + 1];
    giant[..4].copy_from_slice(b"OggS");
    for audio in [
        &[][..],
        b"RIFF\0\0\0\0NOPE",
        &giant,
        &wave(16_000, 1_920_001, 1_920_001),
        &wave(16_000, 1_920_001, u32::MAX),
    ] {
        assert!(matches!(
            client.asr(audio, &mut cancel).await,
            Err(Error::RequestConfig(_))
        ));
    }
    giant.pop();
    let (_sender, mut cancelled) = watch::channel(true);
    assert!(matches!(
        client.asr(&giant, &mut cancelled).await,
        Err(Error::Cancelled)
    ));
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sends_exact_boundary_and_defers_indeterminate_duration_to_the_server() {
    let exact = wave(16_000, 1_920_000, 1_920_000);
    let placeholder = wave(16_000, 1_920_000, u32::MAX);
    let no_rate = wave(0, 6, 6);
    let mut short_fmt = b"RIFF\0\0\0\0WAVEfmt \0\0\0\0data\x79\0\0\0\x01\0\0\0".to_vec();
    short_fmt.resize(12 + 8 + 8 + 121 + 1, 0);
    let unskippable = b"RIFF\0\0\0\0WAVELIST\xff\xff\xff\xff";
    let mut truncated_fmt = b"RIFF\0\0\0\0WAVEdata\x79\0\0\0".to_vec();
    truncated_fmt.extend([0; 122]); // 121 data bytes and one pad byte.
    truncated_fmt.extend_from_slice(b"fmt \xff\xff\xff\xff");
    truncated_fmt.extend([0; 8]);
    truncated_fmt.extend_from_slice(&1u32.to_le_bytes());
    let cases = [
        exact.as_slice(),
        placeholder.as_slice(),
        no_rate.as_slice(),
        WAV_MAGIC,
        short_fmt.as_slice(),
        truncated_fmt.as_slice(),
        unskippable.as_slice(),
    ];
    let server = MockHttp::start(cases.iter().map(|_| success()).collect());
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for audio in cases {
        client.asr(audio, &mut cancel).await.unwrap();
    }
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), cases.len());
    for (request, audio) in requests.iter().zip(cases) {
        assert_audio(request, "audio.wav", audio);
    }
}

#[tokio::test]
async fn returns_the_server_error_once_for_a_recognizable_but_invalid_clip() {
    let server = MockHttp::start(vec![Reply::Json {
        status: 400,
        body: r#"{"error":{"code":"unsupported_audio","message":"Unsupported audio"}}"#.into(),
    }]);
    let (_sender, mut cancel) = watch::channel(false);
    let Err(Error::Api(error)) = client(&server).asr(b"OggS", &mut cancel).await else {
        panic!("expected an API error");
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "unsupported_audio");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
```

- [x] **运行 RED。**

执行 `cargo test -p arbitrate-deepseek --locked --test asr`。预期缺少 ASR 公开符号。加入最小脚手架后重跑，确认成功发送或 WAV 边界断言失败。

- [x] **实现 ASR 与 WAV 时长预检。**

新建 `crates/arbitrate-deepseek/src/asr.rs`:

```rust
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio::sync::watch;

use crate::client::{Client, decode_success};
use crate::error::Error;
use crate::wire::WireObject;

const ENDPOINT_ASR: &str = "/v1/tools/asr";

pub const ASR_MAX_BYTES: usize = 8 << 20;
pub const ASR_MAX_SECONDS: u64 = 120;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AsrResponse {
    pub request_id: String,
    pub text: String,
    /// Server-recognized duration in milliseconds, used for billing.
    pub duration_ms: i64,
}

impl Client {
    /// Upload a complete WAV or Ogg clip and return its transcription.
    pub async fn asr(
        &self,
        audio: &[u8],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<AsrResponse, Error> {
        let filename = audio_filename(audio)?;
        self.retry(cancel, || async {
            let file = Part::bytes(audio.to_vec())
                .file_name(filename)
                .mime_str("application/octet-stream")
                .map_err(|error| Error::RequestConfig(error.without_url().to_string()))?;
            let form = Form::new().part("file", file);
            let response = self.send_multipart_once(ENDPOINT_ASR, form).await?;
            let WireObject(result) =
                decode_success(response, |body| serde_json::from_slice(body)).await?;
            Ok(result)
        })
        .await
    }
}

fn audio_filename(audio: &[u8]) -> Result<&'static str, Error> {
    if audio.is_empty() {
        return Err(Error::RequestConfig("asr audio is empty".into()));
    }
    if audio.len() > ASR_MAX_BYTES {
        return Err(Error::RequestConfig(format!(
            "asr audio must be at most {ASR_MAX_BYTES} bytes, got {}",
            audio.len()
        )));
    }
    if audio.starts_with(b"RIFF") && audio.get(8..12) == Some(b"WAVE".as_slice()) {
        if let Some((data_len, byte_rate)) = wav_duration_parts(&audio[12..])
            && data_len > ASR_MAX_SECONDS * byte_rate
        {
            return Err(Error::RequestConfig(format!(
                "asr audio must be at most {ASR_MAX_SECONDS} seconds"
            )));
        }
        return Ok("audio.wav");
    }
    if audio.starts_with(b"OggS") {
        return Ok("audio.ogg");
    }
    Err(Error::RequestConfig(
        "asr audio must be 16-bit PCM WAV or Ogg Opus (unrecognized magic bytes)".into(),
    ))
}

/// Return the duration as data bytes and bytes per second when both are usable.
fn wav_duration_parts(mut remaining: &[u8]) -> Option<(u64, u64)> {
    let mut byte_rate = 0;
    let mut data_len = 0;
    while let Some((header, payload)) = remaining.split_at_checked(8) {
        let declared = u32::from_le_bytes(header[4..8].try_into().ok()?);
        let size = usize::try_from(declared).ok()?;
        let next = payload.get(size..).and_then(|tail| tail.get(size % 2..));
        match &header[..4] {
            b"data" => {
                data_len = u64::from(declared).min(u64::try_from(payload.len()).ok()?);
            }
            b"fmt " if size >= 12 => {
                next?;
                byte_rate = u64::from(u32::from_le_bytes(payload[8..12].try_into().ok()?));
            }
            _ => {}
        }
        if byte_rate > 0 && data_len > 0 {
            return Some((data_len, byte_rate));
        }

        remaining = next?;
    }
    None
}
```

在 `crates/arbitrate-deepseek/src/lib.rs` 增加两处。

```rust
mod asr;
```

```rust
pub use asr::{ASR_MAX_BYTES, ASR_MAX_SECONDS, AsrResponse};
```

从 12 字节 RIFF 头之后逐块读取 8 字节 chunk 头。分别用切片检查声明长度和奇数长度的 pad，避免在 32 位平台上相加溢出。
`data` 声明长度大于剩余字节时取剩余字节数，允许末块出现占位长度。找不到有效字节率或音频字节时交由服务端验证。只有 `fmt ` 的声明 payload 和 pad 都在缓冲区内，且声明长度至少 12 字节时才采信 byte rate。短或截断的 fmt 无法独立证明超时。回环测试覆盖 121 字节的 data 在前、后接声明为 `u32::MAX` 的截断 fmt，确认请求照常发送。该完整块检查相对静态参考的差异记入验收。比较 `data_len > 120 * byte_rate`，其中 byte rate 从 u32 提升为 u64。Ogg 仅判断 capture pattern，时长和 codec 交给服务端。

- [x] **验证 GREEN。**

```sh
cargo fmt --all
cargo test -p arbitrate-deepseek --locked --test asr
cargo fmt --check --all
cargo clippy -p arbitrate-deepseek --locked --all-targets -- -D warnings
git diff --check
```

预期四项 ASR 用例全部通过，格式、lint 和 diff 检查通过。

- [x] **提交。**

```sh
git add -- crates/arbitrate-deepseek/src/asr.rs crates/arbitrate-deepseek/src/lib.rs crates/arbitrate-deepseek/tests/asr.rs
git commit -m "feat(deepseek): 支持独立 ASR 转写"
```

### 任务 4　TTS 合成

**文件**

- 新建 `crates/arbitrate-deepseek/src/tts.rs`，负责输入验证、请求序列化和二进制响应。
- 修改 `crates/arbitrate-deepseek/src/lib.rs`、`src/client.rs`、`src/error.rs`、`src/retry.rs`，注册模块、复用完整响应读取并增加空音频错误。后续相对路径同属该 crate。
- 新建 `crates/arbitrate-deepseek/tests/tts.rs`，覆盖合成回环用例。

**接口**

- 复用 `Client::retry`、`Client::send_json_once` 和 `han::{TTS_MAX_BILLABLE_CHARS, tts_billable_chars}`。本任务新增 `client::with_success_body` 和 `Error::EmptyAudio`。
- 交付 `Client::tts(&self, request: &TtsRequest, cancel: &mut watch::Receiver<bool>) -> Result<Vec<u8>, Error>`, `TtsRequest { text: String, voice_id: String, format: String }`, `TTS_MAX_BODY_BYTES`, `TTS_VOICE_STELLA`, `TTS_VOICE_TIDE`, `TTS_AUDIO_WAV`、`TTS_AUDIO_PCM`。同时在 crate 根重导出已有的 `TTS_MAX_BILLABLE_CHARS`。
- 以阶段规格 TTS 行和锁定的 `pkg/deepseek/tts.go` 为静态参考。HTTP 接口一次返回完整音频，调用方按成功输入的计费字符数记账。

- [x] **写请求、输入边界和二进制重试红测。**

新建 `crates/arbitrate-deepseek/tests/tts.rs`:

```rust
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::{future, time::Duration};

use arbitrate_deepseek::{
    Client, Error, TTS_AUDIO_PCM, TTS_AUDIO_WAV, TTS_MAX_BILLABLE_CHARS, TTS_MAX_BODY_BYTES,
    TTS_VOICE_STELLA, TTS_VOICE_TIDE, TtsRequest,
};
use mock_http::{MockHttp, Recorded, Reply};
use serde_json::{Value, json};
use tokio::sync::watch;

const AUDIO: &[u8] = b"\0\xff\x80\r\n";

fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        future::ready(())
    })
}

fn binary() -> Reply {
    Reply::Bytes {
        content_type: "application/octet-stream".into(),
        body: AUDIO.to_vec(),
    }
}

fn request(text: &str, voice_id: &str, format: &str) -> TtsRequest {
    TtsRequest {
        text: text.into(),
        voice_id: voice_id.into(),
        format: format.into(),
    }
}

fn assert_wire(request: &Recorded, expected: &Value) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/v1/tools/tts");
    let header = |key| {
        request
            .headers
            .iter()
            .find(|(name, _)| name == key)
            .unwrap()
            .1
            .as_slice()
    };
    assert_eq!(header("authorization"), b"Bearer fixture-key");
    assert_eq!(header("content-type"), b"application/json");
    assert_eq!(header("accept"), b"application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&request.raw_body).unwrap(),
        *expected
    );
}

#[tokio::test]
async fn sends_verbatim_text_and_omits_default_options() {
    let text = " **测试**\n音声 🎧 ";
    let server = MockHttp::start(vec![binary(), binary(), binary()]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for (voice, format) in [
        ("", ""),
        (TTS_VOICE_STELLA, TTS_AUDIO_WAV),
        (TTS_VOICE_TIDE, TTS_AUDIO_PCM),
    ] {
        assert_eq!(
            client
                .tts(&request(text, voice, format), &mut cancel)
                .await
                .unwrap(),
            AUDIO
        );
    }
    let requests = server.requests.lock().unwrap();
    for (recorded, expected) in requests.iter().zip([
        json!({"text": text}),
        json!({"text": text, "voice_id": "stella", "format": "wav"}),
        json!({"text": text, "voice_id": "tide", "format": "pcm"}),
    ]) {
        assert_wire(recorded, &expected);
    }
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn enforces_billing_character_limits_and_closed_voice_and_format_sets() {
    assert_eq!(TTS_MAX_BILLABLE_CHARS, 10_000);
    assert_eq!(TTS_MAX_BODY_BYTES, 64 * 1024);
    let prefix = "a".repeat(9_997) + "々"; // U+3005 is Han, for 9,999 billable characters.
    let exact = prefix.clone() + "〆"; // U+3006 is outside Script=Han.
    let oversized = prefix.clone() + "𠀀"; // U+20000 is Han.
    let controls = "\0".repeat(TTS_MAX_BILLABLE_CHARS);

    let server = MockHttp::start(vec![binary(), binary(), binary()]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for invalid in [
        request("", "", ""),
        request(&oversized, "", ""),
        request("hello", "Stella", ""),
        request("hello", "unknown", ""),
        request("hello", "", "opus"),
        request("hello", "", "WAV"),
    ] {
        assert!(matches!(
            client.tts(&invalid, &mut cancel).await,
            Err(Error::RequestConfig(_))
        ));
    }
    assert!(server.requests.lock().unwrap().is_empty());
    for text in [&prefix, &exact, &controls] {
        assert_eq!(
            client
                .tts(&request(text, "", ""), &mut cancel)
                .await
                .unwrap(),
            AUDIO
        );
    }
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let body = &requests[2].raw_body;
    assert_eq!(body.len(), 60_011);
    assert!(body.len() < TTS_MAX_BODY_BYTES);
    assert_wire(&requests[2], &json!({"text": controls}));
}

#[tokio::test]
async fn retries_truncation_and_transient_statuses_with_identical_json_bytes() {
    let request = request("speak", "tide", "pcm");
    for first in [
        Reply::Truncated {
            status: 200,
            prefix: AUDIO[..2].to_vec(),
            missing: 4,
        },
        Reply::Json {
            status: 429,
            body: "{}".into(),
        },
        Reply::Json {
            status: 503,
            body: "unavailable".into(),
        },
    ] {
        let server = MockHttp::start(vec![first, binary()]);
        let (_sender, mut cancel) = watch::channel(false);
        assert_eq!(
            client(&server).tts(&request, &mut cancel).await.unwrap(),
            AUDIO
        );
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_wire(
            &requests[0],
            &json!({"text": "speak", "voice_id": "tide", "format": "pcm"}),
        );
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }
}

#[tokio::test]
async fn exhausted_binary_body_reads_report_two_transport_attempts() {
    let cut = Reply::Truncated {
        status: 200,
        prefix: AUDIO[..2].to_vec(),
        missing: 4,
    };
    let server = MockHttp::start(vec![cut.clone(), cut, binary()]);
    let (_sender, mut cancel) = watch::channel(false);
    let result = client(&server)
        .tts(&request("speak", "", ""), &mut cancel)
        .await;
    let Err(Error::Exhausted {
        attempts: 2,
        source,
    }) = result
    else {
        panic!("expected to exhaust the two attempts: {result:?}");
    };
    let Error::Transport(source) = *source else {
        panic!("expected transport failure");
    };
    assert!(source.url().is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

fn empty_audio() -> Reply {
    Reply::Bytes {
        content_type: "audio/wav".into(),
        body: Vec::new(),
    }
}

#[tokio::test]
async fn empty_success_can_recover_with_the_same_request() {
    let server = MockHttp::start(vec![empty_audio(), binary()]);
    let (_sender, mut cancel) = watch::channel(false);
    let result = client(&server)
        .tts(&request("speak", "", ""), &mut cancel)
        .await
        .unwrap();
    assert_eq!(result, AUDIO);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
}

#[tokio::test]
async fn two_empty_success_bodies_exhaust_the_retry_budget() {
    let server = MockHttp::start(vec![empty_audio(), empty_audio(), binary()]);
    let (_sender, mut cancel) = watch::channel(false);
    let Err(Error::Exhausted {
        attempts: 2,
        source,
    }) = client(&server)
        .tts(&request("speak", "", ""), &mut cancel)
        .await
    else {
        panic!("expected exhausted empty audio responses");
    };
    assert!(matches!(*source, Error::EmptyAudio));
    assert_eq!(
        source.to_string(),
        "deepseek: tts returned an empty audio body"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn api_bad_request_is_final() {
    let request = request("speak", "", "");
    let (_sender, mut cancel) = watch::channel(false);
    let bad = MockHttp::start(vec![Reply::Json {
        status: 400,
        body: r#"{"error":{"type":"invalid_request","code":"rejected","message":"rejected text"}}"#.into(),
    }, binary()]);
    let Err(Error::Api(error)) = client(&bad).tts(&request, &mut cancel).await else {
        panic!("expected API error");
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.kind, "invalid_request");
    assert_eq!(error.code, "rejected");
    assert_eq!(error.message, "rejected text");
    assert_eq!(bad.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn tts_cancels_while_the_response_body_is_open() {
    let (body_sent, first_part) = std::sync::mpsc::channel();
    let (disconnected, closed) = std::sync::mpsc::channel();
    let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
        chunks: vec!["partial audio".into()],
        body_sent: Some(body_sent),
        disconnected,
    }]);
    let client = client(&server);
    let (sender, mut cancel) = watch::channel(false);
    let task =
        tokio::spawn(async move { client.tts(&request("speak", "", ""), &mut cancel).await });
    let limit = Duration::from_secs(2);
    tokio::task::spawn_blocking(move || first_part.recv_timeout(limit))
        .await
        .unwrap()
        .unwrap();
    sender.send(true).unwrap();
    let result = tokio::time::timeout(limit, task).await.unwrap().unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    tokio::task::spawn_blocking(move || closed.recv_timeout(limit))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
```

- [x] **运行 RED。**

执行 `cargo test -p arbitrate-deepseek --locked --test tts`。预期缺少 TTS 公开符号。加入最小脚手架后重跑，确认原始音频和空 body 断言失败。

- [x] **实现 TTS。**

在 `crates/arbitrate-deepseek/src/client.rs` 保留 `decode_success` 的签名，将完整读 body 和状态分支提取给 `with_success_body`。Chat、Files、FIM、Search 和 ASR 继续使用原来的 JSON helper，TTS 使用新增的通用入口。

```rust
pub(crate) async fn decode_success<T>(
    response: Response,
    decode: impl FnOnce(&[u8]) -> Result<T, serde_json::Error>,
) -> Result<T, Error> {
    with_success_body(response, |body| decode(body).map_err(Error::Decode)).await
}

pub(crate) async fn with_success_body<T>(
    response: Response,
    read: impl FnOnce(&[u8]) -> Result<T, Error>,
) -> Result<T, Error> {
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|error| Error::Transport(error.without_url()))?;
    if status.is_success() {
        read(&body)
    } else {
        Err(Error::Api(ApiError::from_body(status.as_u16(), &body)))
    }
}
```

在 `crates/arbitrate-deepseek/src/error.rs` 增加 `Error::EmptyAudio` 和 Display 分支 `Self::EmptyAudio => f.write_str("deepseek: tts returned an empty audio body")`。错误 source 继续使用现有默认分支。在 `crates/arbitrate-deepseek/src/retry.rs::retryable` 的 `Error::Transport(_) | Error::Decode(_) => true` 分支加入 `| Error::EmptyAudio`。空 2xx 表示响应无效，沿用锁定参考的一次重试。TTS 先收到空 2xx 再收到有效音频时成功，连续空体返回 `Error::Exhausted { attempts: 2, source: EmptyAudio }`。

新建 `crates/arbitrate-deepseek/src/tts.rs`:

```rust
use serde::Serialize;
use tokio::sync::watch;

use crate::client::{Client, with_success_body};
use crate::error::Error;
use crate::han::{TTS_MAX_BILLABLE_CHARS, tts_billable_chars};
use crate::wire::EncodeError;

const ENDPOINT_TTS: &str = "/v1/tools/tts";

/// The published body limit stays above the worst-case JSON encoding
/// allowed by the billing-character limit and the fixed options.
pub const TTS_MAX_BODY_BYTES: usize = 64 << 10;
pub const TTS_VOICE_STELLA: &str = "stella";
pub const TTS_VOICE_TIDE: &str = "tide";
pub const TTS_AUDIO_WAV: &str = "wav";
pub const TTS_AUDIO_PCM: &str = "pcm";

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct TtsRequest {
    /// Text sent verbatim to the server.
    pub text: String,
    /// Empty uses the server default.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub voice_id: String,
    /// Empty uses the server default. PCM is headerless 24 kHz 16-bit mono.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub format: String,
}

impl Client {
    /// Synthesize a complete clip and return its raw audio bytes.
    pub async fn tts(
        &self,
        request: &TtsRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Vec<u8>, Error> {
        validate_tts(request)?;
        let body =
            serde_json::to_vec(request).map_err(|error| Error::Encode(EncodeError::Json(error)))?;
        self.retry(cancel, || async {
            let response = self
                .send_json_once(ENDPOINT_TTS, body.clone().into())
                .await?;
            with_success_body(response, |body| {
                if body.is_empty() {
                    return Err(Error::EmptyAudio);
                }
                Ok(body.to_vec())
            })
            .await
        })
        .await
    }
}

fn validate_tts(request: &TtsRequest) -> Result<(), Error> {
    let count = tts_billable_chars(&request.text);
    if count == 0 {
        return Err(Error::RequestConfig("tts text is empty".into()));
    }
    if count > TTS_MAX_BILLABLE_CHARS {
        return Err(Error::RequestConfig(format!(
            "tts text must be at most {TTS_MAX_BILLABLE_CHARS} billing characters (Han counts twice), got {count}"
        )));
    }
    if !matches!(
        request.voice_id.as_str(),
        "" | TTS_VOICE_STELLA | TTS_VOICE_TIDE
    ) {
        return Err(Error::RequestConfig(format!(
            "tts voice_id must be empty, {TTS_VOICE_STELLA}, or {TTS_VOICE_TIDE}"
        )));
    }
    if !matches!(request.format.as_str(), "" | TTS_AUDIO_WAV | TTS_AUDIO_PCM) {
        return Err(Error::RequestConfig(format!(
            "tts format must be empty, {TTS_AUDIO_WAV}, or {TTS_AUDIO_PCM} (opus is WebSocket-only)"
        )));
    }
    Ok(())
}
```

在 `crates/arbitrate-deepseek/src/lib.rs` 增加两处。

```rust
mod tts;
```

```rust
pub use han::TTS_MAX_BILLABLE_CHARS;
pub use tts::{
    TTS_AUDIO_PCM, TTS_AUDIO_WAV, TTS_MAX_BODY_BYTES, TTS_VOICE_STELLA, TTS_VOICE_TIDE, TtsRequest,
};
```

计费字符最坏情况下编码为 6 字节的 Unicode escape。10,000 计费字符加上最长的固定字段开销 46 字节，最大 60,046 字节，低于 64 KiB。保留 64 KiB 常量作说明，以计费字符数作输入门禁。响应 helper 在可取消的尝试内完整读 body，读中断归 Transport，完整非 2xx 解析 API 错误。2xx 以原始字节返回，完整空 body 返回可重试的 `Error::EmptyAudio`，总预算仍为两次尝试。回环测试复用 `SseUntilDisconnect` 的分块和关闭信号来保持响应打开，验证 TTS 不依赖 Content-Type 判定音频。批 D 沿用既有注入超时用例，M1.4 补工具端点的专项超时复核。

- [x] **验证 GREEN。**

```sh
cargo fmt --all
cargo test -p arbitrate-deepseek --locked --lib --test tts --test chat --test files
cargo fmt --check --all
cargo clippy -p arbitrate-deepseek --locked --all-targets -- -D warnings
git diff --check
```

预期八项 TTS 用例全部通过，格式、lint 和 diff 检查通过。

- [x] **提交。**

```sh
git add -- crates/arbitrate-deepseek/src/tts.rs crates/arbitrate-deepseek/src/client.rs crates/arbitrate-deepseek/src/error.rs crates/arbitrate-deepseek/src/retry.rs crates/arbitrate-deepseek/src/lib.rs crates/arbitrate-deepseek/tests/tts.rs
git commit -m "feat(deepseek): 支持独立 TTS 合成"
```

## 批次验收与归档

- [x] **本地验收。** 从仓库根执行以下命令。逐项核对四个 POST 路径、请求编码、重试预算、终态 API 错误，以及 ASR 和 TTS 的计费输入。记录实际平台、工具链和测试统计。

```sh
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo clippy -p arbitrate-deepseek --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
git diff --check ce3d57f
git diff --exit-code ce3d57f -- Cargo.toml Cargo.lock crates/arbitrate-deepseek/Cargo.toml assets
```

- [x] **原生 CI。** 功能分支 `feat/m1-deepseek-batch-d` 的实现提交 `699f4ee7717a331e4e1ea1d2420d1263e9a67da9` 通过 Linux、macOS、Windows 原生任务。Linux 通过 musl 和 cargo-deny，Windows 通过原生构建。[Linux](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457/job/142636615058) · [macOS](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457/job/142636615575) · [Windows](https://github.com/bluetoblack9/JueHArbitrate/actions/runs/46645811457/job/142636615569)

本机 `aarch64-apple-darwin` 使用 Rust 1.90.0。工作区测试 404 项通过、0 项失败、2 项既有生成器用例忽略。格式检查、工作区严格 Clippy、DeepSeek 全目标严格 Clippy、锁定构建和依赖图检查通过。Cargo.toml、Cargo.lock、DeepSeek crate 清单和冻结资产与基线一致。验收边界见 [Provider 契约](../../m1-provider-contract.md#m11-批-d-验收)。

- [ ] **集成。** 提交并推送验收记录和计划快照。按 [项目 GitHub 流程](../../../AGENTS.md) 创建目标 `main` 的 PR。PR CI 和评审通过后使用 merge commit 保留发布证据引用的实现 SHA。合并后在本地 `main` 执行 `git pull --ff-only origin main`，验证历史纳入批 D，再删除已合并的本地功能分支。
