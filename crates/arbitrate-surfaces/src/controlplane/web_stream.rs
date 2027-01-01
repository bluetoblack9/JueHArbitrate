//! Conversation-scoped live streams. A connection owns its registrations.
use super::{BoxFuture, ConvID, FrontendError, RunEvent, StreamSender, web_topic::Subscription};
use arbitrate_core::{pricing, types::Usage};
use arbitrate_state::atomic::{random_bytes_8, unix_now_secs};
use arbitrate_tools::cancel::CancelSignal;
use hyper::body::{Body, Bytes, Frame};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    convert::Infallible,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, Interval, MissedTickBehavior, interval_at},
};

#[derive(Default)]
struct Hub {
    next_id: u64,
    tabs: HashMap<ConvID, HashMap<u64, mpsc::Sender<Bytes>>>,
}

/// Independent voice uploads and replies use the same tabs, never the chat run.
#[derive(Clone, Default)]
pub struct WebPush(Arc<Mutex<Hub>>);

impl WebPush {
    #[cfg(test)]
    pub(super) fn conversation_count(&self) -> usize {
        self.0.lock().unwrap().tabs.len()
    }

    fn broadcast(&self, conv: &ConvID, event: &str, value: Value) {
        let prefix = if event.is_empty() {
            String::new()
        } else {
            format!("event: {event}\n")
        };
        let data = Bytes::from(format!("{prefix}data: {value}\n\n"));
        let hub = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tabs) = hub.tabs.get(conv) {
            for tx in tabs.values() {
                let _ = tx.try_send(data.clone());
            }
        }
    }

    pub fn voice(&self, conv: &ConvID, text: &str) {
        self.broadcast(conv, "voice", json!({"text":text}));
    }
    pub fn voice_error(&self, conv: &ConvID, error: &str) {
        self.broadcast(conv, "voice-error", json!({"error":error}));
    }
    pub fn reply(&self, conv: &ConvID, text: &str) {
        self.broadcast(conv, "", json!({"conv":conv,"text":text}));
    }

    pub(super) fn subscribe(&self, conv: ConvID, topic: Option<Subscription>) -> EventBody {
        let (tx, rx) = mpsc::channel(16);
        let mut hub = self.0.lock().unwrap_or_else(|e| e.into_inner());
        hub.next_id += 1;
        let id = hub.next_id;
        hub.tabs.entry(conv.clone()).or_default().insert(id, tx);
        drop(hub);
        let period = Duration::from_secs(15);
        let mut beat = interval_at(Instant::now() + period, period);
        beat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let tab = Tab {
            push: self.clone(),
            id,
            conv,
            rx,
            topic,
            beat,
        };
        EventBody {
            first: true,
            next: Box::pin(tab.next()),
        }
    }
}

struct Tab {
    push: WebPush,
    id: u64,
    conv: ConvID,
    rx: mpsc::Receiver<Bytes>,
    topic: Option<Subscription>,
    beat: Interval,
}
impl Drop for Tab {
    fn drop(&mut self) {
        let mut hub = self.push.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tabs) = hub.tabs.get_mut(&self.conv) {
            tabs.remove(&self.id);
            if tabs.is_empty() {
                hub.tabs.remove(&self.conv);
            }
        }
    }
}

impl Tab {
    async fn next(mut self) -> (Self, Option<Bytes>) {
        let bytes = tokio::select! {
            data = self.rx.recv() => data,
            item = async {
                match &mut self.topic {
                    Some(sub) => sub.recv().await,
                    None => std::future::pending().await,
                }
            } => item.map(|v| Bytes::from(format!("event: subagents\ndata: {v}\n\n"))),
            _ = self.beat.tick() => Some(Bytes::from_static(b": ping\n\n")),
        };
        (self, bytes)
    }
}

/// Hyper polls the subscription directly. Dropping the body drops both queues.
pub(super) struct EventBody {
    first: bool,
    next: BoxFuture<'static, (Tab, Option<Bytes>)>,
}
impl Body for EventBody {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let bytes = if std::mem::take(&mut self.first) {
            Bytes::from_static(b"retry: 3000\n\n")
        } else {
            let (tab, data) = std::task::ready!(self.next.as_mut().poll(cx));
            let Some(data) = data else {
                return Poll::Ready(None);
            };
            self.next = Box::pin(tab.next());
            data
        };
        Poll::Ready(Some(Ok(Frame::data(bytes))))
    }
}

struct Run {
    id: String,
    model: String,
    sid: String,
}
impl Run {
    fn new() -> Self {
        let id = match (random_bytes_8(), random_bytes_8()) {
            (Ok(a), Ok(b)) => format!(
                "{:016x}{:016x}",
                u64::from_be_bytes(a),
                u64::from_be_bytes(b)
            ),
            _ => "run-0".to_owned(),
        };
        Self {
            id,
            model: String::new(),
            sid: String::new(),
        }
    }
}

pub(super) struct Streams {
    pub(super) push: WebPush,
    runs: Mutex<HashMap<ConvID, Run>>,
}
impl Streams {
    pub(super) fn new(push: WebPush) -> Self {
        Self {
            push,
            runs: Mutex::default(),
        }
    }
    pub(super) fn finish(&self, conv: &ConvID, text: &str) {
        let run = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(conv);
        let mut value = json!({"conv":conv,"text":text});
        if let Some(run) = run {
            value["run"] = run.id.into();
            if !run.sid.is_empty() {
                value["session_id"] = run.sid.into();
            }
        }
        self.push.broadcast(conv, "", value);
    }

    fn event(&self, conv: &ConvID, ev: RunEvent) {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        let run = runs.entry(conv.clone()).or_insert_with(Run::new);
        let (name, body) = match ev.kind.as_str() {
            "agent_start" => {
                run.model = ev.model;
                return;
            }
            "agent_end" => {
                run.sid = ev.session_id;
                return;
            }
            "text_delta" if !ev.reasoning => ("delta", json!({"run":run.id,"text":ev.delta})),
            "tool_start" | "tool_end" => {
                let end = ev.kind == "tool_end";
                let phase = if end { "end" } else { "start" };
                let mut tool = json!({"run":run.id, "name":ev.name, "id":ev.id, "phase":phase});
                if end && ev.error.is_empty() {
                    tool["ok"] = true.into();
                }
                ("tool", tool)
            }
            "turn_end" => (
                "usage",
                json!({"run":run.id,"prompt":ev.prompt_tokens,"completion":ev.completion_tokens,
                "cache_hit":ev.cache_hit_tokens,"cost_usd":cost(&run.model,&ev,unix_now_secs())}),
            ),
            _ => return,
        };
        drop(runs);
        self.push.broadcast(conv, name, body)
    }
}
impl StreamSender for Streams {
    fn send_stream<'a>(
        &'a self,
        _: CancelSignal,
        conv: &'a ConvID,
        event: RunEvent,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            self.event(conv, event);
            Ok(())
        })
    }
}

fn cost(model: &str, ev: &RunEvent, now: i64) -> f64 {
    pricing::cost(
        model,
        pricing::current_tier(now),
        &Usage {
            prompt_tokens: ev.prompt_tokens,
            completion_tokens: ev.completion_tokens,
            prompt_cache_hit_tokens: ev.cache_hit_tokens,
            prompt_cache_miss_tokens: ev.prompt_tokens.saturating_sub(ev.cache_hit_tokens).max(0),
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[test]
    fn usage_cards_at_fixed_shanghai_peak_and_off_peak() {
        let peak = 1_794_794_400;
        let off = peak + 36000;
        let ev = RunEvent {
            prompt_tokens: 1000,
            completion_tokens: 200,
            cache_hit_tokens: 800,
            ..Default::default()
        };
        let flash = (200.0 * 0.30 + 800.0 * 0.006 + 200.0 * 1.20) / 1e6;
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-12, "{a} vs {b}");
        near(cost("deepseek-flash", &ev, peak), flash);
        near(cost("deepseek-flash", &ev, off), flash / 2.0);
        near(cost("unknown", &ev, peak), flash);
        let glm = cost("glm-5.3", &ev, peak);
        assert!(glm > 0.);
        near(glm, cost("glm-5.3", &ev, off));
        let ev = RunEvent {
            prompt_tokens: 100,
            cache_hit_tokens: 200,
            ..Default::default()
        };
        near(cost("deepseek-flash", &ev, peak), 200.0 * 0.006 / 1e6);
    }

    async fn frame(body: &mut EventBody) -> String {
        let data = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        String::from_utf8(data.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn full_chat_tab_drops_newest_without_blocking_others() {
        let push = WebPush::default();
        let conv = ConvID::new("web", "a").unwrap();
        let mut slow = push.subscribe(conv.clone(), None);
        let mut fast = push.subscribe(conv.clone(), None);
        for tab in [&mut slow, &mut fast] {
            assert_eq!(frame(tab).await, "retry: 3000\n\n");
        }
        let expected = |i| {
            format!(
                "data: {}\n\n",
                json!({"conv":"web:a","text":format!("{i}")})
            )
        };
        for i in 0..17 {
            push.reply(&conv, &i.to_string());
            assert_eq!(frame(&mut fast).await, expected(i));
        }
        for i in 0..16 {
            assert_eq!(frame(&mut slow).await, expected(i));
        }
        push.reply(&conv, "17");
        assert_eq!(frame(&mut slow).await, expected(17));
        drop(slow);
        drop(fast);
        assert!(push.0.lock().unwrap().tabs.is_empty());
    }
}
