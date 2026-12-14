use arbitrate_agent::sysprompt::{Header, SubagentRole, compose, compose_subagent, mode_label};
use arbitrate_tools::permission::{Preference, Workflow};

fn header() -> Header {
    Header {
        cwd: "/test/project%work".into(),
        date: "Wednesday, 2026-06-03".into(),
        project_section: "## Project conventions\n  Keep tabs.\n".into(),
        skill_manifest: "## Available skills\n- fixture\n".into(),
        mcp_section: "## MCP servers\n- fixture-mcp\n".into(),
    }
}

#[test]
fn root_prompt_exact_and_stable() {
    let header = header();
    let expected = include_bytes!("fixtures/system_prompt.txt");
    assert_eq!(compose(&header, "ask").as_bytes(), expected);
    assert_eq!(compose(&header, "ask").as_bytes(), expected);
    let alternate = Header {
        date: "%\t日期  ".into(),
        ..header
    };
    assert!(compose(&alternate, "ask").contains("Today's date: %\t日期   — captured once"));
}

#[test]
fn optional_sections_preserve_bytes() {
    let fixture = include_str!("fixtures/system_prompt.txt");
    let base = fixture
        .split_once("\n## Project conventions")
        .expect("fixture sections")
        .0;
    let mut input = Header {
        cwd: "/test/project%work".into(),
        date: "Wednesday, 2026-06-03".into(),
        ..Header::default()
    };
    assert_eq!(compose(&input, "ask"), base);

    input.skill_manifest = " \r\n\t".into();
    assert_eq!(compose(&input, "ask"), format!("{base}\n \r\n\t"));
    input.project_section = "甲".repeat(200_000);
    input.mcp_section = "乙".repeat(100_000);
    let out = compose(&input, "ask");
    let expected_tail = format!(
        "\n{}\n \r\n\t\n{}",
        input.project_section, input.mcp_section
    );
    assert_eq!(out.strip_prefix(base), Some(expected_tail.as_str()));
}

#[test]
fn workflow_precedes_preference() {
    for (preference, default) in [
        (Preference::Deny, "deny"),
        (Preference::Ask, "ask"),
        (Preference::Yolo, "yolo"),
    ] {
        assert_eq!(mode_label(preference, Workflow::None), default);
        assert_eq!(
            mode_label(preference, Workflow::PlanAnalyze),
            "plan-analyze"
        );
        assert_eq!(
            mode_label(preference, Workflow::PlanExecute),
            "plan-execute"
        );
    }
}

#[test]
fn subagent_extends_shared_prefix() {
    let header = header();
    let prefix =
        include_str!("fixtures/system_prompt.txt").replace("Mode: ask.", "Mode: subagent.");
    for extra in ["", "Research only.\nKeep this line."] {
        let out = compose_subagent(
            &header,
            &SubagentRole {
                description: "inspect callbacks".into(),
                extra: extra.into(),
            },
        );
        let tail = out
            .strip_prefix(&prefix)
            .expect("inherits full shared header");
        let mut lines = tail.lines();
        assert_eq!(lines.next(), Some(""));
        assert_eq!(
            lines.next(),
            Some("You are a subagent spawned by the parent agent for: inspect callbacks.")
        );
        assert_eq!(
            lines.next(),
            Some(
                "Complete the task and return a concise summary as your final message. Do not engage in conversation."
            )
        );
        for expected in extra.lines() {
            assert_eq!(lines.next(), Some(expected));
        }
        assert_eq!(
            lines.next(),
            Some(
                "Your final assistant message will be returned to the parent as a summary. Keep it within ~4000 characters; content past that will be truncated."
            )
        );
        assert!(lines.next().is_none());
        assert!(out.ends_with('\n'));
    }
}
