#[allow(dead_code)]
mod context_support;
mod support;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use arbitrate_agent::{
    Agent, Event,
    suggester::{Predictor, inject_calibration, should_predict},
};
use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall};
use arbitrate_deepseek::strip_reasoning_content;
use arbitrate_tools::cancel::CancelSource;
use context_support::{MockHttp, Reply, body, client, deep, json, response};
use serde_json::{Value, json as value};

fn message(role: &str, content: &str) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        ..Message::default()
    }
}

fn predicted(text: &str) -> Message {
    Message {
        predicted_next: text.into(),
        ..message("assistant", "Pick a target?")
    }
}

fn suggestion(content: &str, finish: &str) -> Reply {
    json(
        200,
        value!({"choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":finish}]}),
    )
}

#[test]
fn suggestion_gate_scans_only_recent_unicode_text() {
    for invitation in [
        "Ready?",
        "快好了？",
        "[d] keep",
        "Step A) stay",
        "Option D",
        "选择 选项 B",
        "SHALL I continue",
        "PLEASE CONFIRM",
        "需要我跑测试",
    ] {
        assert!(should_predict(invitation), "missed {invitation}");
    }
    for finished in [
        String::new(),
        "The tests passed.".into(),
        "完成。".into(),
        format!("?{}", "甲".repeat(300)),
    ] {
        assert!(!should_predict(&finished), "matched {finished}");
    }
    assert!(should_predict(&format!("？{}", "甲".repeat(299))));
}

#[tokio::test]
async fn predictor_sends_only_the_recent_text_transcript() {
    let server = MockHttp::start(vec![suggestion("  \n  “检查文档” \n More", "stop")]);
    let predictor = Predictor::new(client(&server));
    let (_source, cancel) = CancelSource::new();
    let mut user = message("user", "[image: sketch]\n[file: report]");
    user.files.push(FilePart {
        asset: "never-read.pdf".into(),
        ..FilePart::default()
    });
    user.images.push(ImagePart {
        url: "data:image/jpeg;base64,SENSITIVE".into(),
        ..ImagePart::default()
    });
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(ToolCall {
        id: "call-1".into(),
        kind: "function".into(),
        name: "read".into(),
        arguments: "{}".into(),
        ..ToolCall::default()
    });
    assistant.reasoning_content = "retained tool-call reasoning".into();
    let mut tool = message("tool", "report");
    tool.tool_call_id = "call-1".into();
    let mut final_message = predicted("already stored");
    final_message.reasoning_content = "internal final reasoning".into();
    let history = vec![
        message("system", "primary instruction"),
        message("user", "oldest"),
        message("assistant", "old response"),
        user,
        assistant,
        tool,
        message("assistant", "Ready"),
        message("user", "What next?"),
        final_message,
    ];
    let original = history.clone();
    assert_eq!(predictor.suggest(&cancel, &history).await, "检查文档");
    assert_eq!(history, original);

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    assert_eq!(sent.path, "/chat/completions");
    let wire: Value = serde_json::from_slice(&sent.raw_body).unwrap();
    assert_eq!(wire["model"], "deepseek-flash");
    assert_eq!(wire["max_tokens"], 80);
    assert_eq!(wire["thinking"], value!({"type":"disabled"}));
    assert!(wire.get("stream").is_none());
    let messages = wire["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 8);
    assert_eq!(messages[0]["role"], "system");
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("predict the user's next message")
    );
    assert_eq!(
        messages[1],
        value!({"role":"user","content":"[image: sketch]\n[file: report]"})
    );
    assert_eq!(messages[2]["tool_calls"][0]["id"], "call-1");
    assert_eq!(
        messages[2]["reasoning_content"],
        "retained tool-call reasoning"
    );
    assert_eq!(messages[3]["tool_call_id"], "call-1");
    assert_eq!(messages[4], value!({"role":"assistant","content":"Ready"}));
    assert_eq!(messages[5], value!({"role":"user","content":"What next?"}));
    assert_eq!(
        messages[6],
        value!({"role":"assistant","content":"Pick a target?"})
    );
    assert_eq!(
        messages[7],
        value!({"role":"user","content":"<predict-next/>"})
    );
    assert!(!sent.body.contains("predicted_next"));
}

#[tokio::test]
async fn suggestion_gate_and_unicode_filter() {
    let boundary = "汉".repeat(200);
    let too_long = "汉".repeat(201);
    let cases = [
        ("'用 B'", "用 B"),
        ("‘两个字’", "两个字"),
        ("「使用 B」", "使用 B"),
        ("use \"B\"", "use \"B\""),
        ("好的。", ""),
        (" \n  ", ""),
        ("THANK\t  YOU！", ""),
        ("继续吧", ""),
        ("<predict-next/>", ""),
        ("A", ""),
        ("汉", ""),
        (&too_long, ""),
        (&boundary, &boundary),
    ];
    let server = MockHttp::start(
        cases
            .iter()
            .map(|(raw, _)| suggestion(raw, "stop"))
            .collect(),
    );
    let predictor = Predictor::new(client(&server));
    let (_source, cancel) = CancelSource::new();
    for (raw, expected) in cases {
        assert_eq!(
            predictor.suggest(&cancel, &[]).await,
            expected,
            "response {raw:?}"
        );
    }
    assert_eq!(server.requests.lock().unwrap().len(), cases.len());
}

#[tokio::test]
async fn predictor_is_best_effort() {
    let server = MockHttp::start(vec![
        json(200, value!({"choices":[]})),
        suggestion("use target B", "refusal"),
        suggestion("use target B", "content_filter"),
        json(400, value!({"error":{"message":"invalid request"}})),
    ]);
    let predictor = Predictor::new(client(&server));
    let (source, cancel) = CancelSource::new();
    for _ in 0..4 {
        assert_eq!(predictor.suggest(&cancel, &[]).await, "");
    }
    source.cancel();
    assert_eq!(predictor.suggest(&cancel, &[]).await, "");
    assert_eq!(server.requests.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn predictor_cancels_an_inflight_request() {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    let predictor = Predictor::new(client(&server));
    let (source, cancel) = CancelSource::new();
    let waiting = tokio::spawn(async move { predictor.suggest(&cancel, &[]).await });
    let started = tokio::time::timeout(Duration::from_secs(2), async {
        while server.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    source.cancel();
    let prediction = tokio::time::timeout(Duration::from_secs(2), waiting).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    started.expect("the request should start");
    assert_eq!(prediction.expect("cancellation deadline").unwrap(), "");
}

#[tokio::test]
async fn prediction_times_out_in_five_seconds() {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    let predictor = Predictor::new(client(&server));
    let (_source, cancel) = CancelSource::new();
    let start = Instant::now();
    let prediction =
        tokio::time::timeout(Duration::from_secs(8), predictor.suggest(&cancel, &[])).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert_eq!(prediction.expect("prediction deadline"), "");
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[test]
fn calibration_is_copy_only_and_precedes_cleanup() {
    let messages = [
        message("user", "Choose"),
        predicted("Use \"alpha\"\nnow"),
        message("tool", "first"),
        message("tool", "next"),
        message("user", &format!(" {}  ends", "替".repeat(58))),
    ];
    let original = messages.clone();
    let output = inject_calibration(&messages);
    let expected = format!(
        "[calibration] Prior turn predicted the user would say: \"Use \\\"alpha\\\"\\nnow\". They actually said: \"{}…\". Update your model of the user's intent for this turn.",
        "替".repeat(58)
    );
    assert_eq!(output[4], message("system", &expected));
    assert_eq!(output[..4], messages[..4]);
    assert_eq!(output[5], messages[4]);
    assert_eq!(messages, original);
    let prepared = strip_reasoning_content(&output);
    assert_eq!(prepared[4].content, expected);
    assert!(prepared.iter().all(|item| item.predicted_next.is_empty()));
    assert_eq!(messages[1].predicted_next, "Use \"alpha\"\nnow");
}

#[test]
fn calibration_matches_normalized_unicode_and_preserves_conversation_boundaries() {
    for (actual, prediction) in [
        ("用 A", "用 A 方案"),
        ("好的，用 A", "用 A 方案"),
        ("USE  A。", "use A"),
        ("你说使用甲", "使用甲方案"),
        ("稍后执行", "同意，稍后执行吧"),
    ] {
        let original = vec![predicted(prediction), message("user", actual)];
        assert_eq!(inject_calibration(&original), original);
    }
    for original in [
        vec![],
        vec![predicted("choose A")],
        vec![
            predicted("choose A"),
            message("user", "intervening"),
            message("user", "B"),
        ],
        vec![
            predicted("choose A"),
            message("system", "boundary"),
            message("user", "B"),
        ],
        vec![
            predicted("choose A"),
            message("assistant", "no prediction"),
            message("user", "B"),
        ],
    ] {
        assert_eq!(inject_calibration(&original), original);
    }
    for actual in ["", "？！"] {
        let original = vec![predicted("choose A"), message("user", actual)];
        assert_eq!(inject_calibration(&original).len(), 3);
    }
}

#[tokio::test]
async fn completed_deepseek_prompt_can_predict_and_calibrate_next_input() {
    let server = MockHttp::start(vec![
        response("Keep the outline or review the tables?", "stop"),
        suggestion("Keep the outline", "stop"),
        response("I'll review the tables.", "stop"),
    ]);
    let mut agent = Agent::new(deep(&server), Vec::new());
    let first_turn = support::run(&agent, "Review my proposal.").await;
    assert!(matches!(
        first_turn.last(),
        Some(Event::AgentEnd { turns: 1, .. })
    ));
    assert_eq!(server.requests.lock().unwrap().len(), 1);

    let (_source, cancel) = CancelSource::new();
    assert_eq!(
        agent.predict_next(&cancel).await.unwrap(),
        "Keep the outline"
    );
    assert_eq!(agent.messages()[1].predicted_next, "Keep the outline");
    let side_channel = body(&server, 1);
    assert_eq!(side_channel["model"], "deepseek-flash");
    assert_eq!(side_channel["thinking"], value!({"type":"disabled"}));
    assert_eq!(
        side_channel["messages"].as_array().unwrap().last().unwrap()["content"],
        "<predict-next/>"
    );

    support::run(&agent, "Review the tables").await;
    let next_turn = body(&server, 2);
    assert!(next_turn["messages"][2]["content"].as_str().unwrap().starts_with(
        "[calibration] Prior turn predicted the user would say: \"Keep the outline\". They actually said: \"Review the tables\"."
    ));
    assert!(!next_turn.to_string().contains("predicted_next"));
    assert_eq!(agent.messages()[1].predicted_next, "Keep the outline");
}

#[tokio::test]
async fn skips_prediction_without_an_enabled_normal_final_deepseek_reply() {
    for (enabled, text, finish) in [
        (false, "Shall I proceed?", "stop"),
        (true, "Finished the change.", "stop"),
        (true, "Shall I proceed?", "length"),
    ] {
        let server = MockHttp::start(vec![response(text, finish)]);
        let mut config = deep(&server);
        config.suggest = enabled;
        let mut agent = Agent::new(config, Vec::new());
        let (_source, cancel) = CancelSource::new();
        assert_eq!(agent.predict_next(&cancel).await.unwrap(), "");
        assert!(server.requests.lock().unwrap().is_empty());
        support::run(&agent, "Check progress.").await;
        assert_eq!(agent.predict_next(&cancel).await.unwrap(), "");
        assert!(
            agent
                .messages()
                .iter()
                .all(|message| message.predicted_next.is_empty())
        );
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }

    let provider = support::Script::new(vec![support::answer("Shall I proceed?")]);
    let mut agent = Agent::new(provider.config(), Vec::new());
    let (_source, cancel) = CancelSource::new();
    support::run(&agent, "Check progress.").await;
    assert_eq!(agent.predict_next(&cancel).await.unwrap(), "");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}
