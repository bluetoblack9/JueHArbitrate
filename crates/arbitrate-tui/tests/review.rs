use arbitrate_tui::review::{Effort, Request, Target, branch_context};

#[test]
fn aliases_select_the_same_effort_and_keep_flags_with_the_target() {
    for (name, expected) in [
        ("quick", Effort::Quick),
        ("low", Effort::Quick),
        ("medium", Effort::Quick),
        ("thorough", Effort::Thorough),
        ("high", Effort::Thorough),
        ("max", Effort::Thorough),
    ] {
        let review = Request::parse("/code-review", &format!("--fix {name} release --comment"))
            .expect("valid review options");
        assert_eq!(review.effort, expected);
        assert!(review.fix && review.comment);
        assert_eq!(review.target, Target::Branch("release".into()));
    }
    assert_eq!(
        Request::parse("/code-review", "").expect("defaults").target,
        Target::Choose
    );
}

#[test]
fn shorthand_treats_an_effort_word_as_a_branch() {
    let review = Request::parse("/review", " thorough ").expect("a branch named thorough");
    assert_eq!(review.effort, Effort::Quick);
    assert_eq!(review.target, Target::Branch("thorough".into()));
    assert!(!review.fix && !review.comment);
}

#[test]
fn parser_rejects_inputs_that_could_select_the_wrong_diff() {
    for (command, args) in [
        ("/code-review", "high quick"),
        ("/code-review", "main other"),
        ("/code-review", "--unknown"),
        ("/code-review", "-h"),
        ("/review", "--all"),
        ("/review", "name\0suffix"),
    ] {
        assert!(Request::parse(command, args).is_err(), "{command} {args}");
    }
}

#[test]
fn picker_choices_set_the_target_without_overwriting_review_options() {
    let mut review = Request::parse("/code-review", "thorough --fix --comment").expect("options");
    assert_eq!(Request::select("working-tree"), Some(Target::WorkingTree));
    assert_eq!(Request::select("type-branch"), None);
    review.target = Request::select("branch:working-tree").expect("branch selection");
    assert_eq!(review.target, Target::Branch("working-tree".into()));
    assert!(review.fix && review.comment);
    assert_eq!(review.effort, Effort::Thorough);
}

#[test]
fn prompt_uses_the_skill_and_respects_write_and_comment_gates() {
    let review = Request::parse("/review", "").expect("defaults");
    let prompt = review.prompt(
        "Review the current working tree.",
        "Changed files:\n?? 测试.txt",
        true,
    );
    assert!(prompt.contains("\"code-review\" skill") && prompt.contains("测试.txt"));
    assert!(prompt.contains("precision-first") && prompt.contains("read-only"));
    assert!(!prompt.contains("inline PR comments"));

    let review = Request::parse("/code-review", "--fix thorough --comment").expect("options");
    let prompt = review.prompt("Review the current working tree.", "", true);
    assert!(
        prompt.contains("exhaustive recall")
            && prompt.contains("propose")
            && prompt.contains("approval")
    );
    assert!(prompt.contains("inline PR comments"));
    let degraded = review.prompt("Review the current working tree.", "", false);
    assert!(degraded.contains("findings in chat"));
    assert!(!degraded.contains("inline PR comments"));
}

#[test]
fn branch_diff_limit_counts_utf8_bytes_after_trimming() {
    let short = "界".repeat(5_000);
    let formatted = branch_context("base", " 1 file changed ", &format!(" {short}\n"), false)
        .expect("exactly 15,000 bytes");
    assert!(formatted.ends_with(&short));
    let long = format!("{short}é");
    let formatted = branch_context("base", "1 file changed", &long, false).expect("summary");
    assert!(formatted.contains("1 file changed") && formatted.contains("too large"));
    assert!(!formatted.contains(&short));
    assert!(branch_context("base", "", " \n ", false).is_none());
    assert!(
        branch_context("base", "1 file changed", "partial", true)
            .expect("captured prefix")
            .contains("too large")
    );
}
