//! Best-effort next-reply prediction and request-only calibration.

mod calibration;
mod gate;
mod matching;

use std::time::Duration;

use arbitrate_core::types::Message;
use arbitrate_deepseek::{
    Client, strip_reasoning_content,
    wire::{ChatRequest, MODEL_V41_FLASH, ThinkingMode},
};
use arbitrate_tools::cancel::CancelSignal;
use tokio::{sync::watch, time::timeout};

pub use calibration::inject_calibration;
pub use gate::should_predict;

use matching::normalize;

const PREDICTION_TIMEOUT: Duration = Duration::from_secs(5);
const SENTINEL: &str = "<predict-next/>";
const PROMPT: &str = r#"You predict the user's next message in a coding-assistant conversation.

Output ONLY the predicted next message text — no quotes, no explanation,
no "I think the user would say…" preamble. 1 short sentence, ≤ 15 words.

If the prior assistant turn ended in a multiple-choice question
("[A] do X, [B] do Y"), predict the choice the user is most likely
to make + minimal expansion ("A" / "A 方案" / "用 A").

If the prior assistant turn ended ambiguously (no clear next step),
output an empty line.

Never assume facts not in the transcript."#;

/// A DeepSeek side channel for suggesting the user's next message.
#[derive(Clone)]
pub struct Predictor {
    client: Client,
}

impl Predictor {
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    /// Predicts from the latest two user turns. Unavailable or unsuitable results are empty.
    pub async fn suggest(&self, cancel: &CancelSignal, history: &[Message]) -> String {
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return String::new(),
            result = timeout(PREDICTION_TIMEOUT, async {
                let request = prediction_request(history);
                let (_keep_open, mut watch) = watch::channel(false);
                self.client.chat(&request, &mut watch).await
            }) => result,
        };
        if let Ok(Ok(response)) = response
            && let Some(choice) = response.choices.first()
            && !matches!(choice.finish_reason.as_str(), "refusal" | "content_filter")
        {
            return clean_prediction(&choice.message.content).into();
        }
        String::new()
    }
}

fn prediction_request(history: &[Message]) -> ChatRequest {
    let start = history
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, message)| (message.role == "user").then_some(index))
        .nth(1)
        .unwrap_or(0);
    let mut messages = Vec::with_capacity(history.len() - start + 2);
    messages.push(Message {
        role: "system".into(),
        content: PROMPT.into(),
        ..Message::default()
    });
    let mut suffix = strip_reasoning_content(&history[start..]);
    for message in &mut suffix {
        message.images.clear();
        message.files.clear();
    }
    messages.append(&mut suffix);
    messages.push(Message {
        role: "user".into(),
        content: SENTINEL.into(),
        ..Message::default()
    });
    ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages,
        max_tokens: 80,
        thinking: Some(ThinkingMode {
            kind: "disabled".into(),
        }),
        ..ChatRequest::default()
    }
}

fn clean_prediction(raw: &str) -> &str {
    let Some(mut line) = raw.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return "";
    };
    for (opening, closing) in [
        ('"', '"'),
        ('\'', '\''),
        ('“', '”'),
        ('‘', '’'),
        ('「', '」'),
    ] {
        if let Some(inner) = line
            .strip_prefix(opening)
            .and_then(|tail| tail.strip_suffix(closing))
        {
            line = inner.trim();
        }
    }
    if line == SENTINEL || !(2..=200).contains(&line.chars().take(201).count()) {
        return "";
    }
    if matches!(
        normalize(line).as_str(),
        "ok" | "okay"
            | "k"
            | "yes"
            | "yep"
            | "yeah"
            | "sure"
            | "thanks"
            | "thank you"
            | "thx"
            | "great"
            | "cool"
            | "nice"
            | "got it"
            | "alright"
            | "no"
            | "nope"
            | "nah"
            | "continue"
            | "next"
            | "go ahead"
            | "do it"
            | "go for it"
            | "keep going"
            | "好"
            | "好的"
            | "好啊"
            | "可以"
            | "可以的"
            | "嗯"
            | "嗯嗯"
            | "对"
            | "对的"
            | "是"
            | "是的"
            | "没问题"
            | "知道了"
            | "了解"
            | "明白"
            | "明白了"
            | "收到"
            | "谢谢"
            | "谢了"
            | "感谢"
            | "不"
            | "不用"
            | "不要"
            | "不行"
            | "继续"
            | "继续吧"
            | "下一步"
            | "去吧"
    ) {
        return "";
    }
    line
}
