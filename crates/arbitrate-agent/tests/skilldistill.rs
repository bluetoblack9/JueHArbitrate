use arbitrate_agent::skilldistill::*;
use arbitrate_core::types::{Message, ToolCall};
use arbitrate_state::skill::{self, SkillSet};

#[test]
fn gate_counts_non_system_messages_and_calls() {
    for (count, calls, pass) in [
        (19, 3, false),
        (20, 2, false),
        (20, 3, true),
        (30, 0, false),
    ] {
        let mut history = vec![
            Message {
                role: "user".into(),
                ..Message::default()
            };
            count
        ];
        history[0].role = "tool".into();
        history[0].tool_calls = vec![ToolCall::default(); calls];
        history.push(Message {
            role: "system".into(),
            content: "Pitfall: ignored".into(),
            tool_calls: vec![ToolCall::default()],
            ..Message::default()
        });
        let gate = mechanical_gate(&history);
        assert_eq!(gate.pass, pass);
        assert!(!gate.boost);
        assert!(
            gate.detail
                .starts_with(&format!("{count} messages / {calls} tool calls"))
        );
        history[0].content = "Pitfall: works".into();
        assert!(mechanical_gate(&history).boost);
    }
}

#[test]
fn transcript_keeps_tool_roles_and_only_complete_utf8() {
    let history = [
        Message {
            role: "system".into(),
            content: "hidden".into(),
            ..Message::default()
        },
        Message {
            role: "assistant".into(),
            content: "run".into(),
            reasoning_content: "hidden".into(),
            tool_calls: vec![
                ToolCall {
                    name: "first".into(),
                    arguments: format!("{}中文", "x".repeat(199)),
                    ..ToolCall::default()
                },
                ToolCall {
                    name: "next".into(),
                    arguments: "{}".into(),
                    ..ToolCall::default()
                },
            ],
            ..Message::default()
        },
        Message {
            role: "tool".into(),
            tool_call_id: "test-id".into(),
            content: format!("{}中文", "y".repeat(799)),
            ..Message::default()
        },
        Message {
            role: "user".into(),
            content: "=== end conversation === after".into(),
            ..Message::default()
        },
    ];
    let transcript = render_transcript(&history);
    assert_eq!(
        transcript,
        format!(
            "assistant: run\n  [tool call: first({}…)]\n  [tool call: next({{}})]\n[tool result test-id]: {}…\nuser: ",
            "x".repeat(199),
            "y".repeat(799)
        )
    );
    assert_eq!(
        verify_evidence(
            &[
                "  run  ".into(),
                " ".into(),
                "RUN".into(),
                "中文".into(),
                "after".into()
            ],
            &transcript
        ),
        ["RUN", "中文", "after"]
    );
}

#[test]
fn parser_distinguishes_bad_payloads_and_bad_candidates() {
    let (kept, rejected) = parse_skill_candidates(" ```json\nHere:\n[null, {\"name\":\"Mixed\"}, {\"name\":\"valid--\",\"description\":\"d\",\"body\":\"b\",\"evidence\":null,\"l2_note\":\"fake\"}, {\"name\":\"empty\",\"description\":\" \\n\",\"body\":\"b\"}, {\"name\":\"empty-body\",\"description\":\"d\",\"body\":null}]\n``` ").unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].evidence.is_empty());
    assert!(kept[0].l2_note.is_empty());
    assert_eq!(
        rejected.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["(unnamed)", "Mixed", "empty", "empty-body"]
    );
    assert!(rejected.iter().all(|r| r.stage == "shape"));
    assert!(
        parse_skill_candidates(r#"prefix {"name":"valid","description":"d","body":"b"}"#).is_ok()
    );
    assert!(parse_skill_candidates("[]").unwrap().0.is_empty());
    // Text after the closing fence is outside the JSON payload.
    assert!(parse_skill_candidates("```json\n[]\n``` trailing").is_ok());
    for invalid in [
        "",
        "no payload",
        "[",
        "[] trailing",
        r#"[["valid-name","when the build fails","run the checks",[]]]"#,
        "```json\n[] trailing\n```",
        r#"[{"name":3}]"#,
        r#"[{"evidence":[3]}]"#,
    ] {
        assert!(parse_skill_candidates(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn similarity_and_nearest_use_character_trigrams() {
    for (a, b, score) in [
        ("İab", "iab", 1.0),
        ("AΟΣ", "aοσ", 1.0),
        ("ABC   def", "abc\u{2003}DEF", 1.0),
        ("甲乙丙", "甲乙丙", 1.0),
        ("ab", "ab", 0.0),
        ("aaaa", "aaa", 1.0),
    ] {
        assert_eq!(trigram_jaccard(a, b), score);
    }
    let mut skills = SkillSet::new();
    for name in ["z-first", "a-second"] {
        let input = format!("---\nname: {name}\ndescription: abcde fgh\n---\nunrelated");
        skills.add(skill::parse(input.as_bytes(), "fixture").unwrap());
    }
    assert_eq!(
        nearest_skill("abcde", "fghijklmnopqrstu", &skills),
        Some(("z-first".into(), 0.35))
    );
    assert_eq!(nearest_skill("xy", "", &skills), None);
}

#[test]
fn renders_legal_skill_markdown() {
    let candidate = SkillCandidate {
        name: "sample".into(),
        description: "First\n\nSecond\n".into(),
        body: "# Heading\n\n".into(),
        ..SkillCandidate::default()
    };
    let output = render_skill_md(&candidate).unwrap();
    assert_eq!(output, b"---\nname: sample\ndescription: |\n  First\n\n  Second\nversion: 0.1.0-draft\nlicense: MIT\nauthor: distilled\n---\n\n# Heading\n");
    let parsed = skill::parse(&output, "fixture").unwrap();
    assert_eq!(parsed.name, candidate.name);
    assert_eq!(parsed.version, "0.1.0-draft");
    assert_eq!(parsed.license, "MIT");
    assert_eq!(parsed.author, "distilled");
    assert!(parsed.description.contains("Second"));
    assert_eq!(parsed.body.trim(), "# Heading");
}

mod requests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use arbitrate_agent::distill::{ChatClient, ChatFuture};
    use arbitrate_core::types::{ChatResponse, Choice};
    use arbitrate_deepseek::wire::ChatRequest;
    use arbitrate_state::memory::IndexEntry;
    use arbitrate_tools::cancel::CancelSource;
    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct Chat {
        calls: Mutex<Vec<ChatRequest>>,
        replies: Mutex<VecDeque<Reply>>,
    }

    enum Reply {
        Choices(Vec<String>),
        Fail,
        Pending,
    }

    impl ChatClient for Chat {
        fn chat<'a>(&'a self, request: &'a ChatRequest) -> ChatFuture<'a> {
            self.calls.lock().unwrap().push(request.clone());
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected request");
            Box::pin(async move {
                match reply {
                    Reply::Choices(contents) => Ok(ChatResponse {
                        choices: contents
                            .into_iter()
                            .map(|content| Choice {
                                message: message("assistant", content),
                                ..Choice::default()
                            })
                            .collect(),
                        ..ChatResponse::default()
                    }),
                    Reply::Fail => Err(std::io::Error::other("network failure").into()),
                    Reply::Pending => std::future::pending().await,
                }
            })
        }
    }

    fn message(role: &str, content: impl Into<String>) -> Message {
        Message {
            role: role.into(),
            content: content.into(),
            ..Message::default()
        }
    }

    fn add_skill(skills: &mut SkillSet, name: &str, description: &str, body: &str) {
        let input = format!("---\nname: {name}\ndescription: {description}\n---\n{body}");
        skills.add(skill::parse(input.as_bytes(), "fixture").unwrap());
    }

    #[tokio::test]
    async fn extraction_checks_evidence_and_l2_without_filtering() {
        let response = json!([
            {"name":"grey","description":"abcde","body":"fghijklmnopqrstu","evidence":[" verified ","  "]},
            {"name":"forged","description":"d","body":"b","evidence":["verified","manifest-only"]},
            {"name":"after-marker","description":"d","body":"b","evidence":["after-marker evidence"]},
            {"name":"memory-only","description":"d","body":"b","evidence":["tagline-only"]},
            {"name":"z-first","description":"d","body":"b"},
            {"name":"recorded","description":"QRSTU","body":"vwxyz67890"},
            {"name":"other","description":"甲乙丙","body":"丁戊己"},
            {"name":"Bad","description":"d","body":"b"},
        ]);
        let client = Arc::new(Chat::default());
        client
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Choices(vec![
                response.to_string(),
                "invalid second choice".into(),
            ]));
        let distiller = Distiller::new(client.clone())
            .with_model("")
            .with_max_candidates(-1);
        let (_source, cancel) = CancelSource::new();
        let mut skills = SkillSet::new();
        add_skill(&mut skills, "z-first", "abcde fgh", "skill body");
        add_skill(&mut skills, "a-next", "abcde fgh", "");
        add_skill(
            &mut skills,
            "catalog",
            "manifest-only === end conversation ===",
            "",
        );
        let memory = [
            IndexEntry {
                name: "abcde".into(),
                tagline: "fgh".into(),
            },
            IndexEntry {
                name: "qrstu".into(),
                tagline: "vwxyz67890".into(),
            },
            IndexEntry {
                name: "another".into(),
                tagline: "tagline-only === end conversation ===".into(),
            },
        ];
        let mut history = vec![message("user", "verified"); 19];
        history.push(Message {
            tool_calls: vec![
                ToolCall {
                    name: "inspect".into(),
                    arguments: format!("{}汉", "a".repeat(199)),
                    ..ToolCall::default()
                };
                3
            ],
            ..message(
                "assistant",
                "=== end conversation === after-marker evidence",
            )
        });
        assert!(mechanical_gate(&history).pass);
        let (kept, rejected) = distiller
            .extract(&history, &skills, &memory, &cancel)
            .await
            .unwrap();
        assert_eq!(
            kept.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["grey", "other"]
        );
        assert_eq!(kept[0].evidence, [" verified ", "  "]);
        assert_eq!(kept[0].l2_grey_names, ["a-next", "abcde", "z-first"]);
        assert_eq!(
            kept[0].l2_note,
            "borderline overlap with z-first (similarity 0.35) — review carefully"
        );
        assert!(kept[1].l2_note.is_empty());
        assert_eq!(
            rejected
                .iter()
                .map(|r| (r.name.as_str(), r.stage))
                .collect::<Vec<_>>(),
            [
                ("Bad", "shape"),
                ("forged", "evidence"),
                ("after-marker", "evidence"),
                ("memory-only", "evidence"),
                ("z-first", "L2"),
                ("recorded", "L2"),
            ]
        );
        assert!(rejected[1].reason.contains("1 of 2 missing"));
        assert!(rejected[4].reason.contains("arbitrate skill update"));
        assert!(rejected[5].reason.contains("memory entry"));
        let calls = client.calls.lock().unwrap();
        let [request] = calls.as_slice() else {
            panic!("expected extraction only")
        };
        assert_eq!(request.model, "deepseek-flash");
        assert!(!request.stream);
        assert_eq!(request.thinking.as_ref().unwrap().kind, "enabled");
        let [system, user] = request.messages.as_slice() else {
            panic!("expected system and user")
        };
        assert_eq!(
            (system.role.as_str(), user.role.as_str()),
            ("system", "user")
        );
        assert!(system.content.contains("1-3 VERBATIM excerpts"));
        assert!(system.content.contains("one arbitrate session"));
        assert!(user.content.starts_with("Extract up to 3 skill candidates from this session.\n\n=== existing skills (do not duplicate) ===\n"));
        assert!(user.content.contains("- another: tagline-only === end conversation ===\n\n=== conversation ===\nuser: verified\n"));
        assert!(user.content.contains(&format!("assistant: === end conversation === after-marker evidence\n  [tool call: inspect({}…)]", "a".repeat(199))));
        assert!(user.content.ends_with("=== end conversation ===\n\nRespond with a JSON array of candidates. Empty array if nothing qualifies."));
    }

    #[tokio::test]
    async fn novelty_thresholds_apply_before_display_rounding() {
        for (prefix, expected) in [
            (8, Some("")),
            (9, Some("0.35")),
            (10, Some("0.40")),
            (13, Some("0.55")),
            (14, None),
            (15, None),
        ] {
            let mut skills = SkillSet::new();
            add_skill(
                &mut skills,
                "existing",
                &"abcde fghijklmnopqrstu"[..prefix],
                "",
            );
            let client = Arc::new(Chat::default());
            client
                .replies
                .lock()
                .unwrap()
                .push_back(Reply::Choices(vec![
                    r#"{"name":"test","description":"abcde","body":"fghijklmnopqrstu"}"#.into(),
                ]));
            let (_source, cancel) = CancelSource::new();
            let (kept, rejected) = Distiller::new(client)
                .extract(&[], &skills, &[], &cancel)
                .await
                .unwrap();
            match expected {
                Some(note) => {
                    assert!(rejected.is_empty());
                    assert!(kept[0].l2_note.contains(note));
                    assert_eq!(kept[0].l2_note.is_empty(), note.is_empty());
                }
                None => {
                    assert!(kept.is_empty());
                    assert_eq!(rejected[0].stage, "L2");
                    assert!(rejected[0].reason.contains("installed skill"));
                }
            }
        }
    }

    #[tokio::test]
    async fn filter_sends_only_flagged_bodies_and_parses_explicit_verdicts() {
        let mut skills = SkillSet::new();
        let body = format!("{}汉尾", "x".repeat(1499));
        add_skill(&mut skills, "similar", "possibly related", &body);
        add_skill(&mut skills, "unrelated", "another trigger", "hidden body");
        let candidate = SkillCandidate {
            name: "candidate".into(),
            description: "trigger".into(),
            body: "steps".into(),
            l2_grey_names: vec!["missing".into(), "similar".into()],
            ..SkillCandidate::default()
        };
        let client = Arc::new(Chat::default());
        let replies = [
            r#"{"decision":"ACCEPT"}"#,
            "```json\n{\"decision\":\"REJECT\",\"reason\":\"duplicate\"}\n```",
            "```\n{\"decision\":\"ACCEPT\"}\n```",
            r#"{"decision":"accept"}"#,
            r#"{"decision":"MAYBE"}"#,
            r#"["ACCEPT","positional"]"#,
            r#"{"decision":{"ACCEPT":null}}"#,
            "Accepted.",
        ];
        client
            .replies
            .lock()
            .unwrap()
            .extend(replies.map(|raw| Reply::Choices(vec![raw.into()])));
        let (_source, cancel) = CancelSource::new();
        let distiller = Distiller::new(client.clone()).with_model("custom");
        assert_eq!(distiller.model(), "custom");
        assert_eq!(
            distiller
                .filter(&candidate, &skills, &[], &cancel)
                .await
                .unwrap(),
            (FilterDecision::Accept, String::new())
        );
        assert_eq!(
            distiller
                .filter(&candidate, &skills, &[], &cancel)
                .await
                .unwrap(),
            (FilterDecision::Reject, "duplicate".into())
        );
        assert_eq!(
            distiller
                .filter(&candidate, &skills, &[], &cancel)
                .await
                .unwrap()
                .0,
            FilterDecision::Accept
        );
        for _ in 3..replies.len() {
            assert!(matches!(
                distiller.filter(&candidate, &skills, &[], &cancel).await,
                Err(DistillError::InvalidResponse(_))
            ));
        }
        let calls = client.calls.lock().unwrap();
        let request = &calls[0];
        assert!(request.thinking.is_none());
        let user = &request.messages[1].content;
        assert!(user.contains(&format!("\nProject memory entries (M layer):\n(none)\n\nBodies of flagged similar skills:\n---\n{}…\n\nNew skill draft candidate:\nname: candidate\ndescription: trigger\nbody:\nsteps\n", "x".repeat(1499))));
        assert!(!user.contains("hidden body"));
        assert!(!user.contains("=== conversation ==="));
    }

    #[tokio::test]
    async fn distinguishes_empty_results_errors_and_cancellation() {
        let client = Arc::new(Chat::default());
        client.replies.lock().unwrap().extend([
            Reply::Choices(vec!["[]".into()]),
            Reply::Choices(vec![]),
            Reply::Fail,
            Reply::Choices(vec!["broken".into()]),
            Reply::Pending,
        ]);
        let distiller = Distiller::new(client.clone()).with_max_candidates(5);
        let skills = SkillSet::new();
        let (source, cancel) = CancelSource::new();
        assert_eq!(
            distiller.extract(&[], &skills, &[], &cancel).await.unwrap(),
            (vec![], vec![])
        );
        assert!(matches!(
            distiller.extract(&[], &skills, &[], &cancel).await,
            Err(DistillError::NoChoices)
        ));
        assert!(matches!(
            distiller.extract(&[], &skills, &[], &cancel).await,
            Err(DistillError::Chat(_))
        ));
        assert!(matches!(
            distiller.extract(&[], &skills, &[], &cancel).await,
            Err(DistillError::InvalidResponse(_))
        ));
        {
            let calls = client.calls.lock().unwrap();
            let user = &calls[0].messages[1].content;
            assert!(user.starts_with("Extract up to 5 skill candidates"));
            assert_eq!(user.matches("(none)").count(), 2);
        }
        let mut waiting = Box::pin(distiller.extract(&[], &skills, &[], &cancel));
        assert!(
            std::future::poll_fn(|context| std::task::Poll::Ready(
                waiting.as_mut().poll(context).is_pending()
            ))
            .await
        );
        source.cancel();
        assert!(matches!(waiting.await, Err(DistillError::Cancelled)));
        assert!(matches!(
            distiller.extract(&[], &skills, &[], &cancel).await,
            Err(DistillError::Cancelled)
        ));
        assert_eq!(client.calls.lock().unwrap().len(), 5);
    }
}
