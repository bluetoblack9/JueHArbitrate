//! Feishu enterprise bot API and per-application token cache.

use std::{
    borrow::Cow,
    sync::Arc,
    time::{Duration, Instant},
};

use arbitrate_core::config::PushWebhook;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

use crate::cancel::CancelSignal;

use super::webhook::{SendError, exchange};

#[cfg(not(test))]
const API_BASE: &str = "https://open.feishu.cn/open-apis/";
const REFRESH_LEAD: Duration = Duration::from_secs(5 * 60);
const MAX_TEXT_BYTES: usize = 140 * 1024;

#[cfg(test)]
tokio::task_local! {
    static TEST_API_BASE: Url;
}

pub(super) struct TokenCache {
    base: Url,
    app_id: String,
    app_secret: String,
    token: Mutex<Option<Arc<Token>>>,
}

struct Token {
    value: String,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct TokenResponse {
    code: i64,
    #[serde(default)]
    tenant_access_token: String,
    #[serde(default)]
    expire: u64,
}

#[derive(Deserialize)]
struct MessageResponse {
    code: i64,
}

pub(super) fn validate(config: &PushWebhook) -> Result<(), String> {
    for (field, value) in [
        ("app_id", &config.app_id),
        ("app_secret", &config.app_secret),
        ("receive_id", &config.receive_id),
    ] {
        if value.trim().is_empty() {
            return Err(format!("Feishu requires {field}"));
        }
    }
    match config.receive_id_type.as_str() {
        "" | "chat_id" | "open_id" | "user_id" | "union_id" | "email" => Ok(()),
        _ => Err(
            "invalid Feishu receive_id_type (valid: chat_id, open_id, user_id, union_id, email)"
                .into(),
        ),
    }
}

impl TokenCache {
    pub(super) fn new(app_id: &str, app_secret: &str) -> Self {
        #[cfg(not(test))]
        let base = Url::parse(API_BASE).expect("valid Feishu base URL");
        #[cfg(test)]
        let base = TEST_API_BASE.try_with(Clone::clone).unwrap_or_else(|_| {
            Url::parse("http://127.0.0.1:0/open-apis/").expect("valid unused fixture base URL")
        });
        Self {
            base,
            app_id: app_id.into(),
            app_secret: app_secret.into(),
            token: Mutex::new(None),
        }
    }

    async fn token(&self, client: &Client, cancel: &CancelSignal) -> Result<Arc<Token>, SendError> {
        let mut cached = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SendError::Cancelled),
            cache = self.token.lock() => cache,
        };
        if let Some(token) = cached.as_ref()
            && token.expires_at.saturating_duration_since(Instant::now()) > REFRESH_LEAD
        {
            return Ok(token.clone());
        }

        let request = client
            .post(self.endpoint("auth/v3/tenant_access_token/internal"))
            .json(&json!({"app_id": self.app_id, "app_secret": self.app_secret}));
        let (status, bytes) = exchange(request, cancel, true).await?;
        if !status.is_success() {
            return Err(SendError::Http(status));
        }
        let reply: TokenResponse = serde_json::from_slice(&bytes)
            .map_err(|_| SendError::Response("invalid Feishu token response"))?;
        if reply.code != 0 {
            return Err(SendError::Business("token endpoint", reply.code));
        }
        if reply.tenant_access_token.is_empty() || reply.expire == 0 {
            return Err(SendError::Response(
                "Feishu token response requires token and positive expiry",
            ));
        }
        let expires_at = Instant::now()
            .checked_add(Duration::from_secs(reply.expire))
            .ok_or(SendError::Response("invalid Feishu token expiry"))?;
        let token = Arc::new(Token {
            value: reply.tenant_access_token,
            expires_at,
        });
        *cached = Some(token.clone());
        Ok(token)
    }

    async fn invalidate(&self, used: &Arc<Token>, cancel: &CancelSignal) -> Result<(), SendError> {
        let mut cached = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SendError::Cancelled),
            cache = self.token.lock() => cache,
        };
        if cached
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, used))
        {
            *cached = None;
        }
        Ok(())
    }

    fn endpoint(&self, path: &str) -> Url {
        self.base.join(path).expect("valid Feishu endpoint")
    }

    pub(super) async fn send(
        &self,
        client: &Client,
        config: &PushWebhook,
        text: &str,
        cancel: &CancelSignal,
    ) -> Result<(), SendError> {
        let id_type = match config.receive_id_type.as_str() {
            "" => "chat_id",
            id_type => id_type,
        };
        let mut url = self.endpoint("im/v1/messages");
        url.query_pairs_mut()
            .append_pair("receive_id_type", id_type);
        let inner = json!({"text": truncate(text)}).to_string();
        let payload = json!({"receive_id": config.receive_id, "msg_type":"text", "content": inner});
        let mut token = self.token(client, cancel).await?;
        for attempt in 0..2 {
            let request = client
                .post(url.clone())
                .bearer_auth(&token.value)
                .json(&payload);
            let result = match exchange(request, cancel, true).await {
                Ok((status, _)) if !status.is_success() => Err(SendError::Http(status)),
                Ok((_, bytes)) => {
                    let reply: MessageResponse = serde_json::from_slice(&bytes)
                        .map_err(|_| SendError::Response("invalid Feishu message response"))?;
                    if reply.code == 0 {
                        return Ok(());
                    }
                    Err(SendError::Business("message endpoint", reply.code))
                }
                Err(err) => Err(err),
            };
            if attempt != 0 || cancel.is_cancelled() {
                return result;
            }
            match &result {
                Err(SendError::Http(status)) if status.is_server_error() => {}
                Err(
                    SendError::Transport
                    | SendError::Business(_, 99991663 | 99991664 | 99991668 | 99991671 | 99991672),
                ) => {
                    self.invalidate(&token, cancel).await?;
                    token = self.token(client, cancel).await?;
                }
                _ => return result,
            }
        }
        unreachable!("delivery returns after at most two attempts")
    }
}

pub(super) fn notification_text<'a>(title: &'a str, body: &'a str) -> Cow<'a, str> {
    match (title, body) {
        ("", body) => body.into(),
        (title, "") => title.into(),
        (title, body) => format!("{title}\n{body}").into(),
    }
}

fn truncate(text: &str) -> Cow<'_, str> {
    if text.len() <= MAX_TEXT_BYTES {
        return text.into();
    }
    const SUFFIX: &str = "…(truncated)";
    let mut end = MAX_TEXT_BYTES - SUFFIX.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{SUFFIX}", &text[..end]).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelSource;
    use crate::routines::webhook::{PushService, probe};
    use serde_json::Value;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        time::timeout,
    };

    const TOKEN_PATH: &str = "/open-apis/auth/v3/tenant_access_token/internal";
    const MESSAGE_PATH: &str = "/open-apis/im/v1/messages?receive_id_type=chat_id";

    async fn request(listener: &TcpListener) -> (TcpStream, String, Value) {
        timeout(Duration::from_secs(3), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let len = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).await.unwrap();
            (stream, head, serde_json::from_slice(&body).unwrap())
        })
        .await
        .expect("fixture request timed out")
    }

    async fn respond(stream: &mut TcpStream, status: u16, response: Value) {
        let data = response.to_string();
        stream.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).as_bytes()).await.unwrap();
    }

    async fn authorize(listener: &TcpListener, token: &str) {
        let (mut stream, head, body) = request(listener).await;
        assert!(head.starts_with("POST "));
        assert_eq!(head.split_whitespace().nth(1), Some(TOKEN_PATH));
        assert_eq!(
            body,
            json!({"app_id":"fixture-app","app_secret":"fixture-secret"})
        );
        respond(
            &mut stream,
            200,
            json!({"code":0,"tenant_access_token":token,"expire":7200}),
        )
        .await;
    }

    async fn loopback_endpoint() -> (TcpListener, Url) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!(
            "http://{}/open-apis/",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        (listener, base)
    }

    async fn fixture() -> (TcpListener, Arc<TokenCache>, Client) {
        let (listener, base) = loopback_endpoint().await;
        let cache =
            TEST_API_BASE.sync_scope(base, || TokenCache::new("fixture-app", "fixture-secret"));
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        (listener, Arc::new(cache), client)
    }

    fn send_task(
        cache: Arc<TokenCache>,
        client: Client,
        receive_id: &str,
        text: String,
    ) -> tokio::task::JoinHandle<Result<(), SendError>> {
        let target = PushWebhook {
            receive_id: receive_id.into(),
            ..Default::default()
        };
        let (_, cancel) = CancelSource::new();
        tokio::spawn(async move { cache.send(&client, &target, &text, &cancel).await })
    }

    fn assert_message(head: &str, body: &Value, token: &str) {
        assert!(head.starts_with("POST "));
        assert_eq!(head.split_whitespace().nth(1), Some(MESSAGE_PATH));
        assert!(head.contains(&format!("authorization: Bearer {token}\r\n")));
        assert_eq!(body["msg_type"], "text");
        assert!(body["content"].is_string());
    }

    fn feishu_target() -> PushWebhook {
        PushWebhook {
            format: "feishu".into(),
            url: "file:///ignored".into(),
            events: vec!["cron.completed".into()],
            app_id: "fixture-app".into(),
            app_secret: "fixture-secret".into(),
            receive_id: "fixture-recipient".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn push_service_delivers_a_feishu_notification_and_waits_for_the_reply() {
        let (listener, base) = loopback_endpoint().await;
        let service = TEST_API_BASE
            .sync_scope(base, || PushService::new(&[feishu_target()]))
            .unwrap();
        let (_source, cancel) = CancelSource::new();
        let dispatched = tokio::spawn(service.dispatcher(cancel)(
            "cron.completed".into(),
            "任务完成".into(),
            "报告已保存".into(),
        ));

        authorize(&listener, "dispatch-token").await;
        let (mut message, head, body) = request(&listener).await;
        assert_message(&head, &body, "dispatch-token");
        assert_eq!(body["receive_id"], "fixture-recipient");
        let text: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
        assert_eq!(text, json!({"text": "任务完成\n报告已保存"}));
        assert!(!dispatched.is_finished());
        respond(&mut message, 200, json!({"code":0})).await;
        dispatched.await.unwrap();
    }

    #[tokio::test]
    async fn probe_delivers_only_the_feishu_test_body_and_bypasses_subscriptions() {
        let (listener, base) = loopback_endpoint().await;
        let target = feishu_target();
        let (_source, cancel) = CancelSource::new();
        let probed =
            tokio::spawn(TEST_API_BASE.scope(base, async move { probe(&target, &cancel).await }));

        authorize(&listener, "probe-token").await;
        let (mut message, head, body) = request(&listener).await;
        assert_message(&head, &body, "probe-token");
        assert_eq!(body["receive_id"], "fixture-recipient");
        let text: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            text,
            json!({"text": "If you can read this, your arbitrate feishu bot push is configured correctly."})
        );
        respond(&mut message, 200, json!({"code":0})).await;
        probed.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_send_waiting_to_invalidate_a_token_does_not_wait_for_refresh() {
        let cache = TokenCache::new("fixture-app", "fixture-secret");
        let token = Arc::new(Token {
            value: "old".into(),
            expires_at: Instant::now() + Duration::from_secs(60),
        });
        let mut refreshing = cache.token.lock().await;
        *refreshing = Some(token.clone());
        let (source, cancel) = CancelSource::new();
        let invalidating = cache.invalidate(&token, &cancel);
        tokio::pin!(invalidating);
        tokio::select! {
            biased;
            result = &mut invalidating => panic!("refresh lock bypassed: {result:?}"),
            () = std::future::ready(()) => source.cancel(),
        }
        assert!(matches!(
            timeout(Duration::from_secs(1), invalidating).await,
            Ok(Err(SendError::Cancelled))
        ));
        assert!(Arc::ptr_eq(refreshing.as_ref().unwrap(), &token));
    }

    #[tokio::test]
    async fn concurrent_sends_share_auth_and_stale_responses_preserve_refreshed_token() {
        let (listener, cache, client) = fixture().await;
        let one = send_task(
            cache.clone(),
            client.clone(),
            "one",
            notification_text("题", "正文").into_owned(),
        );
        let two = send_task(
            cache,
            client,
            "two",
            notification_text("题", "正文").into_owned(),
        );
        authorize(&listener, "old").await;

        let (mut first, first_head, first_body) = request(&listener).await;
        let (mut second, second_head, second_body) = request(&listener).await;
        assert_message(&first_head, &first_body, "old");
        assert_message(&second_head, &second_body, "old");
        assert_ne!(first_body["receive_id"], second_body["receive_id"]);
        let text: Value = serde_json::from_str(first_body["content"].as_str().unwrap()).unwrap();
        assert_eq!(text, json!({"text":"题\n正文"}));

        respond(&mut first, 200, json!({"code":99991664})).await;
        authorize(&listener, "fresh").await;
        let (mut first_retry, head, body) = request(&listener).await;
        assert_message(&head, &body, "fresh");
        assert_eq!(body, first_body);
        respond(&mut first_retry, 200, json!({"code":0})).await;

        respond(&mut second, 200, json!({"code":99991664})).await;
        let (mut second_retry, head, body) = request(&listener).await;
        assert_message(&head, &body, "fresh");
        assert_eq!(body, second_body);
        respond(&mut second_retry, 200, json!({"code":0})).await;
        one.await.unwrap().unwrap();
        two.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn server_failure_reuses_token_and_consumes_retry_even_on_later_token_error() {
        let (listener, cache, client) = fixture().await;
        let task = send_task(cache, client, "recipient", "𐐀".repeat(40_000));
        authorize(&listener, "shared").await;
        let (mut message, head, body) = request(&listener).await;
        assert_message(&head, &body, "shared");
        let content: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
        let text = content["text"].as_str().unwrap();
        assert!(text.ends_with("…(truncated)"));
        assert!(text.len() <= 140 * 1024);
        assert!(text.len() > 140 * 1024 - 4);
        respond(&mut message, 503, json!({})).await;

        let (mut retry, head, retry_body) = request(&listener).await;
        assert_message(&head, &retry_body, "shared");
        assert_eq!(retry_body, body);
        respond(
            &mut retry,
            200,
            json!({"code":99991663,"msg":"sensitive response"}),
        )
        .await;
        let err = task.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("99991663"));
        assert!(!err.contains("sensitive response"));
    }

    #[tokio::test]
    async fn cached_token_is_reused_across_notifications_then_refreshed_before_expiry() {
        let (listener, cache, client) = fixture().await;
        for (index, token) in ["initial", "initial", "new"].into_iter().enumerate() {
            if index == 2 {
                *cache.token.lock().await = Some(Arc::new(Token {
                    value: "initial".into(),
                    expires_at: Instant::now() + Duration::from_secs(60),
                }));
            }
            let task = send_task(cache.clone(), client.clone(), "recipient", "text".into());
            if index != 1 {
                authorize(&listener, token).await;
            }
            let (mut message, head, body) = request(&listener).await;
            assert_message(&head, &body, token);
            respond(&mut message, 200, json!({"code":0})).await;
            task.await.unwrap().unwrap();
        }
    }
}
