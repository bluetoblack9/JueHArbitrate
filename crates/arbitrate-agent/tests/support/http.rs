#![allow(dead_code)]
#[path = "../../../../tests/support/mock_http.rs"]
mod mock_http;
use arbitrate_agent::{AgentConfig, Lane};
pub use mock_http::{MockHttp, Reply};
use std::{sync::Arc, time::Duration};
pub fn deep(server: &MockHttp) -> AgentConfig {
    let client = arbitrate_deepseek::Client::with_options(
        "test".into(),
        format!("http://{}", server.addr).parse().unwrap(),
        Duration::from_secs(4),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|_| async {});
    let mut cfg = AgentConfig::new(Lane::DeepSeek(Arc::new(client)), "");
    cfg.retry_backoff = Duration::ZERO;
    cfg
}
pub fn sse(body: &str) -> Reply {
    Reply::Sse {
        chunks: vec![body.into()],
        delay_ms: 0,
    }
}
pub fn response(text: &str, finish: &str) -> Reply {
    sse(&format!(
        "data: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({"choices":[{"delta":{"content":text},"finish_reason":finish}]})
    ))
}
pub fn body(server: &MockHttp, i: usize) -> serde_json::Value {
    serde_json::from_str(&server.requests.lock().unwrap()[i].body).unwrap()
}
