use arbitrate_tui::{markdown::ThemeKind, replay::write_replay};

#[test]
fn empty_history_writes_nothing() {
    let mut output = Vec::new();
    write_replay(&[], 80, ThemeKind::Dark, &mut output).unwrap();
    assert!(output.is_empty());
}

#[test]
fn replay_shares_live_renderers_and_indexes_calls_per_assistant() {
    use arbitrate_core::types::{Message, ToolCall};
    use arbitrate_tui::{render::Block, replay::replay_lines};

    let user = |text: &str| Message {
        role: "user".into(),
        content: text.into(),
        ..Message::default()
    };
    let assistant = |text: &str, name: &str| Message {
        role: "assistant".into(),
        content: text.into(),
        reasoning_content: "hidden history".into(),
        tool_calls: vec![ToolCall {
            id: "same".into(),
            name: name.into(),
            arguments: "{}".into(),
            ..ToolCall::default()
        }],
        ..Message::default()
    };
    let tool = |text: &str| Message {
        role: "tool".into(),
        content: text.into(),
        tool_call_id: "same".into(),
        ..Message::default()
    };
    let history = [
        Message {
            role: "system".into(),
            content: "skip".into(),
            ..Message::default()
        },
        user("检查 @src"),
        tool("isolated"),
        assistant("**done**", "first"),
        tool("结果"),
        user("again"),
        tool("stale"),
        assistant("", "second"),
        tool("output"),
    ];
    let expected = [
        Block::User("检查 @src".into()),
        Block::Assistant {
            text: "**done**".into(),
            reasoning: String::new(),
            continued: false,
        },
        Block::Tool {
            streamed_bytes: 0,
            name: "first".into(),
            args: "{}".into(),
            result: "结果".into(),
            error: None,
            elapsed: None,
            tokens: None,
        },
        Block::User("again".into()),
        Block::Tool {
            streamed_bytes: 0,
            name: "second".into(),
            args: "{}".into(),
            result: "output".into(),
            error: None,
            elapsed: None,
            tokens: None,
        },
    ];
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        let lines: Vec<_> = expected
            .iter()
            .flat_map(|block| block.lines(36, theme))
            .collect();
        assert_eq!(replay_lines(&history, 36, theme), lines);
    }
}

#[test]
fn replay_renders_persisted_skill_error_with_two_diffs() {
    use arbitrate_agent::TOOL_ERROR_PREFIX;
    use arbitrate_core::types::{Message, ToolCall};
    use arbitrate_tui::{render::Block, replay::replay_lines};

    let reason = "patch failed\n```diff\n+first\n-before\n```\n~~~diff\n+second\n-old\n~~~";
    let args = r#"{"name":"guide"}"#;
    let history = [
        Message {
            role: "assistant".into(),
            tool_calls: vec![ToolCall {
                id: "skill".into(),
                name: "Skill".into(),
                arguments: args.into(),
                ..ToolCall::default()
            }],
            ..Message::default()
        },
        Message {
            role: "tool".into(),
            content: format!("{TOOL_ERROR_PREFIX}{reason}"),
            tool_call_id: "skill".into(),
            ..Message::default()
        },
    ];
    let live = Block::Tool {
        name: "Skill".into(),
        args: args.into(),
        result: String::new(),
        streamed_bytes: 0,
        error: Some(reason.into()),
        elapsed: None,
        tokens: None,
    };
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        assert_eq!(replay_lines(&history, 64, theme), live.lines(64, theme));
    }
}
