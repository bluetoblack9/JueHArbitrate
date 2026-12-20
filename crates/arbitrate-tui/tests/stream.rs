use std::time::Duration;

use arbitrate_agent::Event;
use arbitrate_core::types::Message;
use arbitrate_tui::{
    agent_stream::{Stream, StreamView},
    markdown::ThemeKind,
    model::Mode,
    render::Block,
    statusbar::UsageSnapshot,
};

#[test]
fn threshold_keeps_final_reasoning_after_body_already_committed() {
    let mut stream = Stream::default();
    let view = StreamView {
        width: 80,
        height: 14,
        show_reasoning: true,
        theme: ThemeKind::Dark,
    };
    let mut mode = Mode::Ask;
    let mut event = |event| {
        stream.event(
            event,
            Duration::ZERO,
            view,
            &mut mode,
            UsageSnapshot::default(),
        )
    };
    let delta = |delta: &str, reasoning| Event::MessageDelta {
        delta: delta.into(),
        reasoning,
    };
    assert!(event(delta("check", true)).is_empty());
    assert!(event(delta("first\n", false)).iter().any(|block| matches!(
        block, Block::Assistant { text, reasoning, .. } if text == "first\n" && reasoning.is_empty()
    )));
    let end = Event::MessageEnd {
        message: Message {
            role: "assistant".into(),
            content: "first\n".into(),
            reasoning_content: "check".into(),
            ..Message::default()
        },
    };
    let final_blocks = event(end);
    assert_eq!(final_blocks.len(), 1);
    assert!(
        matches!(&final_blocks[0], Block::Assistant {text,reasoning,continued:true} if text.is_empty() && reasoning == "check")
    );
}

struct Harness {
    stream: Stream,
    mode: Mode,
    view: StreamView,
}

impl Harness {
    fn new(show_reasoning: bool) -> Self {
        let mut stream = Stream::default();
        stream.start(Duration::ZERO);
        Self {
            stream,
            mode: Mode::Ask,
            view: StreamView {
                width: 80,
                height: 14,
                show_reasoning,
                theme: ThemeKind::Dark,
            },
        }
    }

    fn event(&mut self, event: Event, seconds: u64) -> Vec<Block> {
        self.stream.event(
            event,
            Duration::from_secs(seconds),
            self.view,
            &mut self.mode,
            UsageSnapshot::default(),
        )
    }

    fn delta(&mut self, text: &str, reasoning: bool) -> Vec<Block> {
        self.event(
            Event::MessageDelta {
                delta: text.into(),
                reasoning,
            },
            0,
        )
    }

    fn end(&mut self, content: &str, reasoning: &str) -> Vec<Block> {
        self.event(
            Event::MessageEnd {
                message: Message {
                    role: "assistant".into(),
                    content: content.into(),
                    reasoning_content: reasoning.into(),
                    ..Message::default()
                },
            },
            3,
        )
    }
}

#[test]
fn soft_threshold_preserves_trailing_empty_row_and_pending_source() {
    let mut h = Harness::new(false);
    assert!(h.delta("first\n", false).is_empty());
    let blocks = h.delta("second\nthird", false);
    assert!(
        matches!(&blocks[..], [Block::Assistant {text,continued:false,..}] if text == "first\nsecond\n")
    );
    let end = h.end("first\nsecond\nthird", "hidden");
    assert!(
        matches!(&end[..], [Block::Assistant {text,continued:true,reasoning}] if text == "third" && reasoning.is_empty())
    );
}

#[test]
fn open_fence_defers_at_soft_limit_and_reopens_after_hard_limit() {
    let mut h = Harness::new(false);
    assert!(h.delta("~~", false).is_empty());
    assert!(h.delta("~~rust\nfirst\nsecond\n", false).is_empty());
    let blocks = h.delta("third\nfourth\nfifth\nlast", false);
    assert!(
        matches!(&blocks[..], [Block::Assistant {text,continued:false,..}]
        if text == "~~~~rust\nfirst\nsecond\nthird\nfourth\nfifth\n~~~~")
    );
    assert!(h.delta("\n~~~~", false).is_empty());
    let end = h.end(
        "~~~~rust\nfirst\nsecond\nthird\nfourth\nfifth\nlast\n~~~~",
        "",
    );
    assert!(
        matches!(&end[..], [Block::Assistant {text,continued:true,..}] if text == "~~~~rust\nlast\n~~~~")
    );
    assert_eq!(
        h.stream.bytes,
        "~~~~rust\nfirst\nsecond\nthird\nfourth\nfifth\nlast\n~~~~".len()
    );
}

#[test]
fn narrow_resize_checks_accumulated_width_only_after_body_delta() {
    let mut h = Harness::new(false);
    h.view.width = 0;
    assert!(h.delta("abcdefghijklmn", false).is_empty());
    h.view.width = 4;
    assert!(h.delta("thought", true).is_empty());
    assert!(
        matches!(&h.delta("o", false)[..], [Block::Assistant {text,..}] if text == "abcdefghijklmno")
    );
    assert!(h.end("abcdefghijklmno", "thought").is_empty());
}

#[test]
fn final_assistant_can_arrive_without_deltas_and_tool_only_stays_quiet() {
    let mut h = Harness::new(true);
    assert!(h.end("", "planning a tool call").is_empty());
    assert!(
        matches!(&h.end("whole body", "entire thought")[..], [Block::Assistant {text,reasoning,continued:false}] if text == "whole body" && reasoning == "entire thought")
    );
}

#[test]
fn tool_streams_keep_independent_pending_tails_and_end_once() {
    let mut h = Harness::new(false);
    for id in ["A", "B"] {
        h.event(
            Event::ToolExecStart {
                call_id: id.into(),
                name: id.into(),
                args: id.into(),
            },
            0,
        );
    }
    for id in ["A", "B"] {
        let blocks = h.event(
            Event::ToolDelta {
                call_id: id.into(),
                name: id.into(),
                reasoning: false,
                delta: format!("{id}1\n{id}2\n{id}3"),
            },
            1,
        );
        assert!(
            matches!(&blocks[..], [Block::ToolChunk {name,text}] if name == id && text == &format!("{id}1\n{id}2\n"))
        );
    }
    let end_b = Event::ToolExecEnd {
        call_id: "B".into(),
        name: "B".into(),
        args: String::new(),
        result: "usage: completion 21\nB1\nB2\nB3".into(),
        err: None,
    };
    let blocks = h.event(end_b.clone(), 2);
    assert!(
        matches!(&blocks[..], [Block::ToolChunk {text,..},Block::Tool {result,tokens:Some(21),elapsed:Some(elapsed),..}]
        if text == "B3" && result == "usage: completion 21\n" && *elapsed == Duration::from_secs(2))
    );
    assert!(h.event(end_b, 2).is_empty());
    let preview = h.stream.preview(Duration::from_secs(3), h.view);
    assert!(
        preview
            .iter()
            .any(|line| line.to_string().contains("✓ 1 done"))
    );
    assert!(preview.iter().any(|line| line.to_string().contains("A3")));
    assert!(preview.iter().all(|line| !line.to_string().contains("B3")));
    assert_eq!(h.stream.bytes, 0);
}

#[test]
fn live_preview_uses_localized_clock_and_names_skill_before_assistant_body() {
    use arbitrate_core::i18n::{self, Arg};

    let mut h = Harness::new(true);
    let waiting = h.stream.preview(Duration::from_secs(61), h.view);
    assert!(
        waiting[0]
            .to_string()
            .contains(&i18n::t("view.thinking_ms", &[Arg::Int(1), Arg::Int(1)]))
    );
    h.event(
        Event::ToolExecStart {
            call_id: "skill".into(),
            name: "Skill".into(),
            args: r#"{"name":"useful-guide"}"#.into(),
        },
        0,
    );
    h.delta("assistant body", false);
    h.delta("assistant reasoning", true);
    let lines: Vec<_> = h
        .stream
        .preview(Duration::from_secs(2), h.view)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(lines[0].contains("✦ skill: useful-guide … · 2s"));
    let body = lines
        .iter()
        .position(|line| line.contains("assistant body"))
        .expect("visible assistant text");
    let reasoning = lines
        .iter()
        .position(|line| line.contains("assistant reasoning"))
        .expect("visible reasoning");
    assert!(body < reasoning);
}

#[test]
fn plan_events_transition_without_running_authorization_again() {
    use arbitrate_tools::tools::plan::{Status, Step};
    let mut h = Harness::new(false);
    h.event(
        Event::PlanProposalApproved {
            steps: vec!["run".into()],
        },
        0,
    );
    assert_eq!(h.mode, Mode::Execute);
    h.event(
        Event::PlanStepUpdated {
            steps: vec![Step {
                text: "run".into(),
                status: Status::Completed,
            }],
            current_idx: 0,
        },
        1,
    );
    assert_eq!(h.stream.plan_current, 0);
    let notices = h.event(
        Event::PlanProposalAdjustRequested {
            feedback: "中".repeat(100),
        },
        2,
    );
    assert_eq!(h.mode, Mode::Analyze);
    assert!(matches!(&notices[..],[Block::Notice(text)] if text.matches('中').count()<=60));
    h.event(Event::PlanProposalCancelled, 3);
    assert_eq!(h.mode, Mode::Ask);
    assert!(h.stream.plan_steps.is_empty());
}

#[test]
fn tool_message_does_not_stop_the_model_clock_or_duplicate_the_footer() {
    let mut h = Harness::new(false);
    h.event(Event::TurnStart { index: 1 }, 0);
    h.event(
        Event::MessageEnd {
            message: Message {
                role: "tool".into(),
                ..Default::default()
            },
        },
        1,
    );
    h.end("done", "");
    h.event(
        Event::ErrorEvent {
            err: "truncated".into(),
        },
        4,
    );
    h.event(
        Event::TurnEnd {
            index: 1,
            tool_calls: 2,
            usage: arbitrate_core::types::Usage {
                completion_tokens: 90,
                ..Default::default()
            },
        },
        6,
    );
    let end = Event::AgentEnd {
        turns: 1,
        tool_calls: 2,
        usage: Default::default(),
    };
    assert_eq!(h.event(end.clone(), 7).len(), 1);
    assert!(h.event(end, 8).is_empty());
    let summary = h.stream.stats.exit_summary(Default::default());
    assert!(summary[0].contains("1 turns · 2 tools"));
    assert!(summary[1].contains("llm 3s") && summary[1].contains("30 tok/s"));
}
#[test]
fn active_skill_and_result_have_emphasis_and_streamed_output_keeps_full_byte_count() {
    use ratatui::style::Modifier;
    let mut h = Harness::new(false);
    let args = r#"{"name":"guide"}"#.to_owned();
    h.event(
        Event::ToolExecStart {
            call_id: "a".into(),
            name: "Skill".into(),
            args: args.clone(),
        },
        0,
    );
    let lines = h.stream.preview(Duration::ZERO, h.view);
    assert!(
        lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content.contains("guide") && s.style.add_modifier.contains(Modifier::BOLD))
    );
    let text = "甲\n乙\n丙";
    h.event(
        Event::ToolDelta {
            call_id: "a".into(),
            name: "Skill".into(),
            delta: text.into(),
            reasoning: false,
        },
        1,
    );
    let blocks = h.event(
        Event::ToolExecEnd {
            call_id: "a".into(),
            name: "Skill".into(),
            result: text.into(),
            args,
            err: None,
        },
        2,
    );
    let summary = blocks.last().unwrap().lines(80, ThemeKind::Dark);
    assert!(summary[0].to_string().contains("11 bytes"));
}

#[test]
fn failed_stream_flushes_tail_and_keeps_receiving_without_waiting_spinner() {
    let mut h = Harness::new(false);
    h.event(Event::TurnStart { index: 1 }, 1);
    assert!(h.delta("partial", false).is_empty());
    let blocks = h.event(
        Event::ErrorEvent {
            err: "failed".into(),
        },
        2,
    );
    assert!(
        matches!(&blocks[..], [Block::Assistant {text, ..}, Block::Error(_)] if text == "partial")
    );
    assert!(h.stream.preview(Duration::from_secs(3), h.view).is_empty());
    h.event(
        Event::TurnEnd {
            index: 1,
            usage: Default::default(),
            tool_calls: 0,
        },
        4,
    );
    assert!(h.stream.close(Duration::from_secs(5), h.view).is_empty());
    assert!(h.stream.stats.exit_summary(Default::default())[0].contains("1 turns"));
}

#[test]
fn later_turn_can_reuse_a_completed_tool_id() {
    let mut h = Harness::new(false);
    for index in 1..=2 {
        h.event(Event::TurnStart { index }, 0);
        let args = format!("call {index}");
        h.event(
            Event::ToolExecStart {
                call_id: "same".into(),
                name: "tool".into(),
                args: args.clone(),
            },
            1,
        );
        let end = Event::ToolExecEnd {
            call_id: "same".into(),
            name: "tool".into(),
            args: String::new(),
            result: format!("output {index}"),
            err: None,
        };
        let blocks = h.event(end.clone(), 2);
        assert!(matches!(blocks.as_slice(), [Block::Tool {args: actual, ..}] if actual == &args));
        assert!(h.event(end, 2).is_empty());
        h.event(
            Event::TurnEnd {
                index,
                tool_calls: 1,
                usage: Default::default(),
            },
            3,
        );
    }
}

#[test]
fn a_partial_closing_fence_does_not_end_the_carried_code_block() {
    let mut h = Harness::new(false);
    let prefix = "~~~~rust\nfirst\nsecond\nthird\nfourth\nfifth\n";
    let pending = format!("{prefix}~~~~");
    let blocks = h.delta(&pending, false);
    assert!(matches!(
        &blocks[..],
        [Block::Assistant { text, continued: false, .. }] if text == &pending
    ));
    let end = h.delta(" still code\nlast\n~~~~\n", false);
    assert!(matches!(
        &end[..],
        [Block::Assistant { text, continued: true, .. }]
            if text == "~~~~rust\n~~~~ still code\nlast\n~~~~\n"
    ));
    assert!(
        h.end(&format!("{pending} still code\nlast\n~~~~\n"), "")
            .is_empty()
    );
}
