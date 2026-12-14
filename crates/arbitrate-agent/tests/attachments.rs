#[allow(dead_code)]
mod context_support;
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use arbitrate_agent::{
    Agent, AgentConfig, Event, Lane,
    fileroute::Router,
    hooks::{HookError, HookFuture, PrePromptHook, PrePromptIn, PrePromptOut},
};
use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall};
use arbitrate_deepseek::OwnedFileResolver;
use arbitrate_state::{
    assets::{load_doc_bytes, store_doc},
    session::{Session, Store},
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use context_support::{MockHttp, Project, Reply, body, client, deep, json, response};
use serde_json::{Value, json as value};
use support::{Script, answer, done, msg, run};

fn upload(id: &str, expiry: i64) -> Reply {
    json(200, value!({"id":id, "expires_at":expiry, "page_count":1}))
}

fn assert_agent_end(events: &[Event], expected: usize) {
    assert!(
        matches!(events.last(), Some(Event::AgentEnd { turns, .. }) if *turns == expected),
        "{events:?}"
    );
}

async fn run_with_files(agent: &Agent, text: &str, files: Vec<FilePart>) -> Vec<Event> {
    let (_source, cancel) = CancelSource::new();
    let mut events = agent.prompt_files(text, Vec::new(), files, cancel).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async move {
        let mut transcript = Vec::new();
        while let Some(event) = events.recv().await {
            transcript.push(event);
        }
        transcript
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn same_history_two_lanes() {
    let project = Project::new();
    project.write("manual.pdf", b"document");
    let server = MockHttp::start(vec![upload("submit-id", 0), response("Seen", "stop")]);
    let api = Arc::new(client(&server));
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(api.clone()),
        None,
    );
    let (_source, cancel) = CancelSource::new();
    let (routed, files) = router.route(&cancel, "Review @manual.pdf").await;
    assert_eq!(files[0].file_id, "submit-id");

    let initial_user = Message {
        images: vec![ImagePart {
            asset: "fixture.png".into(),
            url: String::new(),
        }],
        files: files.clone(),
        ..msg("user", &routed)
    };
    let assistant = Message {
        tool_calls: vec![ToolCall {
            id: "read-result".into(),
            name: "read".into(),
            kind: "function".into(),
            arguments: r#"{ "path": "manual.pdf" }"#.into(),
            ..ToolCall::default()
        }],
        reasoning_content: "tool turn reasoning".into(),
        ..msg("assistant", "")
    };
    let tool = Message {
        name: "read".into(),
        tool_call_id: "read-result".into(),
        reasoning_content: "private tool state".into(),
        ..msg("tool", "manual loaded")
    };
    let last_assistant = Message {
        predicted_next: "Select the outline".into(),
        reasoning_content: "private final reasoning".into(),
        ..msg("assistant", "Which part?")
    };
    let original = vec![initial_user, assistant, tool, last_assistant];

    let image_reads = Arc::new(AtomicUsize::new(0));
    let reads = image_reads.clone();
    let image_loader = Arc::new(move |asset: &str| {
        assert_eq!(asset, "fixture.png");
        reads.fetch_add(1, Ordering::SeqCst);
        Ok("data:image/png;base64,cGljdHVyZQ==".into())
    });
    let resolver = Arc::new(OwnedFileResolver::new(
        Some(Arc::new(|_| {
            panic!("a live ID must never be read or uploaded again")
        })),
        Some(api.clone()),
        None,
    ));
    let mut deepseek = AgentConfig::new(Lane::DeepSeek(api), "");
    deepseek.image_loader = Some(image_loader.clone());
    deepseek.file_resolver = Some(resolver.clone());
    let deepseek = Agent::new(deepseek, original.clone());
    assert_agent_end(&run(&deepseek, "Inspect tables").await, 1);
    let requests = body(&server, 1);
    let messages = requests["messages"].as_array().unwrap();
    assert_eq!(
        messages[0]["content"],
        value!([
            {"type":"text", "text":routed},
            {"type":"image_url", "image_url":{"url":"data:image/png;base64,cGljdHVyZQ=="}},
            {"type":"file", "file_id":"submit-id"}
        ])
    );
    assert_eq!(messages[1]["reasoning_content"], "tool turn reasoning");
    assert!(messages[2].get("reasoning_content").is_none());
    assert!(messages[3].get("reasoning_content").is_none());
    assert!(
        messages
            .iter()
            .all(|message| message.get("predicted_next").is_none())
    );
    assert_eq!(messages[4]["role"], "system");
    let calibration = messages[4]["content"].as_str().unwrap();
    assert!(calibration.starts_with("[calibration]"));
    assert!(
        messages[5]["content"]
            .as_str()
            .unwrap()
            .starts_with("Inspect tables")
    );
    assert_eq!(&deepseek.messages()[..original.len()], original.as_slice());

    let provider = Script::new(vec![answer("Seen")]);
    let mut generic = provider.config();
    generic.image_loader = Some(image_loader);
    generic.file_resolver = Some(resolver);
    let generic = Agent::new(generic, original.clone());
    assert_agent_end(&run(&generic, "Inspect tables").await, 1);
    let generic_requests = provider.requests.lock().unwrap();
    let messages = &generic_requests[0].messages;
    assert_eq!(
        messages[0].content,
        format!(
            "{routed}\n\n[image: 1 张图片未透传 — 当前 provider 不支持图片输入]\n\n[file: 1 个文档未透传 — 当前 provider 不支持文件输入]"
        )
    );
    assert_eq!(
        messages[1].tool_calls[0].arguments,
        r#"{ "path": "manual.pdf" }"#
    );
    assert_eq!(messages[2].tool_call_id, "read-result");
    assert_eq!(messages[2].tool_name, "read");
    assert_eq!(messages[4].role, "system");
    assert_eq!(messages[4].content, calibration);
    assert_eq!(&generic.messages()[..original.len()], original.as_slice());
    for agent in [&generic, &deepseek] {
        assert!(
            agent
                .messages()
                .iter()
                .all(|message| !message.content.starts_with("[calibration]"))
        );
    }
    assert_eq!(image_reads.load(Ordering::SeqCst), 1);
    let network_calls = server.requests.lock().unwrap();
    assert_eq!(
        network_calls
            .iter()
            .map(|request| request.path.as_str())
            .collect::<Vec<_>>(),
        ["/files", "/chat/completions"]
    );
}

#[tokio::test]
async fn resolve_once_and_degrade_missing_assets() {
    let project = Project::new();
    let assets = project.paths.project_assets(&project.cwd);
    let asset = store_doc(&assets, "chart.pdf", b"durable content").unwrap();
    let server = MockHttp::start(vec![
        upload("new-text-id", 300),
        upload("new-rich-id", 300),
        response("First reply", "stop"),
        response("Second reply", "stop"),
    ]);
    let mut config = deep(&server);
    config.model = "fixture-nonvision".into();
    config.image_loader = Some(Arc::new(|_| panic!("nonvision request resolved an image")));
    config.file_resolver = Some(Arc::new(OwnedFileResolver::new(
        Some(Arc::new(move |asset| {
            load_doc_bytes(&assets, asset).map_err(|error| error.to_string())
        })),
        Some(Arc::new(client(&server))),
        Some(Arc::new(|| 100)),
    )));
    let text = FilePart {
        asset: asset.clone(),
        file_id: "expired-id".into(),
        expires_at: 100,
        purpose: "text_recognition".into(),
    };
    let history = vec![Message {
        files: vec![
            FilePart {
                file_id: "permanent-id".into(),
                ..FilePart::default()
            },
            text.clone(),
            FilePart {
                file_id: String::new(),
                ..text
            },
            FilePart {
                asset,
                purpose: "rich_layout_recognition".into(),
                ..FilePart::default()
            },
            FilePart {
                asset: "000000000000.pdf".into(),
                ..FilePart::default()
            },
        ],
        images: vec![ImagePart {
            asset: "unreadable.png".into(),
            ..ImagePart::default()
        }],
        ..msg("user", "Previously attached")
    }];
    let agent = Agent::new(config, history.clone());
    assert_agent_end(&run(&agent, "Read the chart").await, 1);
    assert_agent_end(&run(&agent, "Check the chart again").await, 1);
    for index in [2, 3] {
        let request = body(&server, index);
        let parts = request["messages"][0]["content"].as_array().unwrap();
        assert!(
            parts[0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Previously attached\n\n[file: 000000000000.pdf — 附件不可用: ")
        );
        assert_eq!(
            parts[1..],
            [
                value!({"type":"file","file_id":"permanent-id"}),
                value!({"type":"file","file_id":"new-text-id"}),
                value!({"type":"file","file_id":"new-text-id"}),
                value!({"type":"file","file_id":"new-rich-id"}),
            ]
        );
    }
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].path, "/files");
    assert_eq!(requests[1].path, "/files");
    assert!(requests[0].body.contains("\r\n\r\ntext_recognition\r\n"));
    assert!(
        requests[1]
            .body
            .contains("\r\n\r\nrich_layout_recognition\r\n")
    );
    assert_eq!(agent.messages()[0], history[0]);
}

#[tokio::test]
async fn failed_eager_upload_still_sends_an_in_band_marker() {
    let project = Project::new();
    project.write("report.docx", b"recoverable bytes");
    let server = MockHttp::start(vec![
        json(400, value!({"error":{"message":"fixture upload rejected"}})),
        response("I can work from the text.", "stop"),
    ]);
    let api = Arc::new(client(&server));
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(api.clone()),
        None,
    );
    let (_source, cancel) = CancelSource::new();
    let (text, files) = router.route(&cancel, "Read @report.docx").await;
    assert!(files.is_empty());
    let stored = project.stored();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        load_doc_bytes(&project.paths.project_assets(&project.cwd), &stored[0]).unwrap(),
        b"recoverable bytes"
    );
    let agent = Agent::new(AgentConfig::new(Lane::DeepSeek(api), ""), Vec::new());
    assert_agent_end(&run_with_files(&agent, &text, files).await, 1);
    let request = body(&server, 1);
    let prompt = request["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.starts_with("Read @report.docx\n\n[file: report.docx — 上传失败: "));
    assert!(prompt.contains("fixture upload rejected"));
    assert_eq!(agent.messages()[0].content, prompt);
    assert!(agent.messages()[0].files.is_empty());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

const INJECTED: &[&str] = &[
    "<soul>Keep SQLite</soul>",
    "<memory-index>storage rules</memory-index>",
    "<context type=\"hook\" name=\"check\">current data</context>",
];

struct Decorate(&'static str);

impl PrePromptHook for Decorate {
    fn on_pre_prompt<'a>(
        &'a self,
        _input: PrePromptIn<'a>,
        _cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
        Box::pin(async {
            Ok(PrePromptOut {
                user_text: self.0.into(),
                prepend: INJECTED.iter().map(|text| (*text).into()).collect(),
                ..PrePromptOut::default()
            })
        })
    }
}

fn calibration_config(
    mut config: AgentConfig,
    enabled: bool,
    effective: &'static str,
) -> AgentConfig {
    config.system_prompt = "Frozen system prompt".into();
    config.suggest = enabled;
    config.mode_label = "plan-execute".into();
    config.max_turns = 2;
    config.auto_continue = true;
    config
        .hooks
        .register_pre_prompt("fixture", Arc::new(Decorate(effective)));
    config
}

fn text_messages(wire: &Value) -> Vec<(String, String)> {
    wire["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| {
            (
                message["role"].as_str().unwrap().into(),
                message["content"].as_str().unwrap().into(),
            )
        })
        .collect()
}

fn assert_calibration_requests(
    turns: &[Vec<(String, String)>],
    initial: usize,
    effective: &str,
    calibrates: bool,
) {
    let [first, retry, continuation] = turns else {
        panic!("two model turns and one retry expected")
    };
    assert_eq!(first, retry);
    assert_eq!(first[0], ("system".into(), "Frozen system prompt".into()));
    let after_injection = initial + INJECTED.len();
    for (message, text) in first[initial..after_injection].iter().zip(INJECTED) {
        assert_eq!(message, &("user".into(), (*text).into()));
    }
    if calibrates {
        assert_eq!(
            first[after_injection],
            (
                "system".into(),
                "[calibration] Prior turn predicted the user would say: \"Keep SQLite\". They actually said: \"Prefer a text file\". Update your model of the user's intent for this turn.".into()
            )
        );
    }
    assert_eq!(first.len(), after_injection + usize::from(calibrates) + 1);
    let actual = first.last().unwrap();
    assert_eq!(actual.0, "user");
    assert!(
        actual
            .1
            .starts_with(&format!("{effective}\n\n[Mode: plan-execute —"))
    );
    assert!(
        continuation
            .iter()
            .all(|(_, text)| !text.starts_with("[calibration]"))
    );
    assert_eq!(
        continuation
            .iter()
            .filter(|(_, text)| text.starts_with("<soul>"))
            .count(),
        1
    );
    assert!(continuation.last().unwrap().1.starts_with("continue"));
}

#[tokio::test]
async fn restored_calibration_uses_effective_input_on_first_turn_and_retry_only() {
    let project = Project::new();
    let store = Store::at(project.paths.sessions()).unwrap();
    for (enabled, intervening_user, effective, calibrates) in [
        (true, false, "Prefer a text file", true),
        (true, false, "Keep SQLite", false),
        (false, false, "Prefer a text file", false),
        (true, true, "Prefer a text file", false),
    ] {
        let mut session = Session::new(
            "deepseek-flash",
            project.cwd.to_str().unwrap(),
            "Frozen system prompt",
            false,
            false,
        )
        .unwrap();
        session
            .messages
            .push(msg("user", "How should we store this?"));
        session.messages.push(Message {
            predicted_next: "Keep SQLite".into(),
            ..msg("assistant", "Keep SQLite or pick another option?")
        });
        if intervening_user {
            session.messages.push(msg("user", "Pending earlier input"));
        }
        let id = session.id.clone();
        let mut writer = store.create(session).unwrap();
        writer.save_atomic().unwrap();
        drop(writer);
        let writer = store.open_for_resume(&id).unwrap().writer;
        let history = writer.session().messages.clone();
        let initial = history.len() + 1;
        assert_eq!(history[1].predicted_next, "Keep SQLite");
        drop(writer);

        let server = MockHttp::start(vec![
            response("", "stop"),
            response("First reply", "stop"),
            response("Second reply", "stop"),
        ]);
        let dedicated = Agent::new(
            calibration_config(deep(&server), enabled, effective),
            history.clone(),
        );
        assert_agent_end(&run(&dedicated, "raw input").await, 2);
        let turns: Vec<_> = (0..3)
            .map(|index| {
                let request = body(&server, index);
                assert!(!request.to_string().contains("predicted_next"));
                text_messages(&request)
            })
            .collect();
        assert_calibration_requests(&turns, initial, effective, calibrates);

        let provider = Script::new(vec![
            vec![done("stop")],
            answer("First reply"),
            answer("Second reply"),
        ]);
        let generic = Agent::new(
            calibration_config(provider.config(), enabled, effective),
            history.clone(),
        );
        assert_agent_end(&run(&generic, "raw input").await, 2);
        let turns: Vec<Vec<_>> = provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| {
                request
                    .messages
                    .iter()
                    .map(|message| (message.role.clone(), message.content.clone()))
                    .collect()
            })
            .collect();
        assert_calibration_requests(&turns, initial, effective, calibrates);

        for agent in [&dedicated, &generic] {
            let messages = agent.messages();
            assert_eq!(&messages[1..initial], history.as_slice());
            assert!(
                messages
                    .iter()
                    .all(|message| !message.content.starts_with("[calibration]"))
            );
        }
    }
}
