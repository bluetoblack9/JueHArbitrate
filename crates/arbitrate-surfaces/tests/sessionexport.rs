use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall, Usage};
use arbitrate_state::session::{SCHEMA_VERSION, Session};
use arbitrate_surfaces::sessionexport::{render, render_opt};

fn sample_session() -> Session {
    Session {
        schema_version: SCHEMA_VERSION,
        id: "20260121-103045-0123456789abcdef".to_string(),
        created_at: 1_768_991_445, // 2026-01-21T10:30:45Z
        updated_at: 1_768_993_365, // 2026-01-21T11:02:45Z
        model: "deepseek-flash".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: "/tmp/proj".to_string(),
        system_prompt: "You are seek, a coding agent.".to_string(),
        turns: 3,
        tool_calls: 3,
        usage: Usage {
            prompt_tokens: 1234,
            completion_tokens: 567,
            total_tokens: 1801,
            prompt_cache_hit_tokens: 890,
            prompt_cache_miss_tokens: 344,
        },
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: "20260120-090000-fedcba9876543210".to_string(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![
            Message {
                role: "user".to_string(),
                content: "帮我看看 session 包有哪些测试".to_string(),
                images: vec![
                    ImagePart {
                        asset: "shot-20260121.png".to_string(),
                        url: String::new(),
                    },
                    ImagePart {
                        asset: String::new(),
                        url: "https://example.com/diagram.png".to_string(),
                    },
                ],
                ..Default::default()
            },
            Message {
                role: "assistant".to_string(),
                reasoning_content: "用户想要测试清单。\n先 grep 一下。".to_string(),
                tool_calls: vec![ToolCall {
                    index: Some(0),
                    id: "call_grep1".to_string(),
                    kind: "function".to_string(),
                    name: "grep".to_string(),
                    arguments: r#"{"pattern":"func Test","path":"internal/session"}"#.to_string(),
                }],
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: "call_grep1".to_string(),
                content: format!(
                    "session_test.go:17 func TestSave\nsession_test.go:44 func TestLoad\n{}",
                    "listproject_test.go:5 func TestListProject\n".repeat(40)
                ),
                ..Default::default()
            },
            Message {
                role: "assistant".to_string(),
                content: "共 3 个测试文件、42 个测试函数。".to_string(),
                reasoning_content: "数完了。".to_string(),
                ..Default::default()
            },
            Message {
                role: "system".to_string(),
                content: "Context compacted.".to_string(),
                ..Default::default()
            },
            Message {
                role: "developer".to_string(),
                content: "Custom role message.".to_string(),
                ..Default::default()
            },
        ],
    }
}

#[test]
fn render_multi_turn_role_sections_and_metadata() {
    let md = render(&sample_session());
    for want in [
        "# arbitrate session 20260121-103045-0123456789abcdef\n\n",
        "- **Model**: deepseek-flash\n",
        "- **Created**: 2026-01-21T10:30:45Z\n",
        "- **Updated**: 2026-01-21T11:02:45Z\n",
        "- **CWD**: /tmp/proj\n",
        "- **Branched from**: 20260120-090000-fedcba9876543210\n",
        "- **Turns**: 3 · **Tool calls**: 3\n",
        "- **Tokens**: prompt 1,234 · completion 567 · total 1,801 · cache hit 890\n",
        "<details>\n<summary>System prompt · 29 chars</summary>\n\nYou are seek, a coding agent.\n\n</details>\n\n",
        "---\n\n## User\n\n帮我看看 session 包有哪些测试\n\n",
        "---\n\n## Assistant\n\n```thinking\n用户想要测试清单。\n先 grep 一下。\n```\n\n",
        "---\n\n## Tool · grep (call_grep1)\n\n",
        "---\n\n## System\n\nContext compacted.\n\n",
        "---\n\n## developer\n\nCustom role message.\n\n",
    ] {
        assert!(md.contains(want), "missing {want:?} in:\n{md}");
    }

    // Out-of-range timestamps (< year 0 or > year 9999) render `Unix seconds: <secs>`.
    let mut out_of_range = sample_session();
    out_of_range.created_at = -62_167_219_201;
    out_of_range.updated_at = 253_402_300_800;
    out_of_range.system_prompt = "中文提示\n".to_string();
    let md_oob = render(&out_of_range);
    assert!(
        md_oob.contains("- **Created**: Unix seconds: -62167219201\n"),
        "missing pre-0000 unix fallback:\n{md_oob}"
    );
    assert!(
        md_oob.contains("- **Updated**: Unix seconds: 253402300800\n"),
        "missing post-9999 unix fallback:\n{md_oob}"
    );
    assert!(
        md_oob.contains("<summary>System prompt · 5 chars</summary>\n\n中文提示\n\n</details>\n\n"),
        "system prompt char count or trailing newline mismatch:\n{md_oob}"
    );
}

#[test]
fn render_tool_calls_and_results_folded() {
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "20260121-103045-0123456789abcdef".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 9,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![
            Message {
                role: "assistant".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: "c_bad".to_string(),
                        name: "bad_json".to_string(),
                        arguments: "  not-json-at-all  ".to_string(),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c_null".to_string(),
                        name: "null_json".to_string(),
                        arguments: "null".to_string(),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c_arr".to_string(),
                        name: "arr_json".to_string(),
                        arguments: "[1, 2]".to_string(),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c_num".to_string(),
                        name: "num_json".to_string(),
                        arguments: "42".to_string(),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c_empty_obj".to_string(),
                        name: "empty_obj".to_string(),
                        arguments: "  {}  ".to_string(),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c_empty".to_string(),
                        name: "empty_str".to_string(),
                        arguments: String::new(),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c_ws".to_string(),
                        name: "ws_str".to_string(),
                        arguments: "  \n\t ".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: "c_bad".to_string(),
                content: "first line\r\nsecond line\nthird line".to_string(),
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: "c_null".to_string(),
                content: "a".repeat(250),
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: "c_arr".to_string(),
                content: "   \n\t  ".to_string(),
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: "c_num".to_string(),
                content: "exact short".to_string(),
                ..Default::default()
            },
        ],
    };

    let md = render(&sess);
    for want in [
        "- **bad_json** · `not-json-at-all`\n",
        "- **null_json** · `null`\n",
        "- **arr_json** · `[1, 2]`\n",
        "- **num_json** · `42`\n",
        "- **empty_obj** · `{}`\n",
        "- **empty_str**\n",
        "- **ws_str**\n",
        "## Tool · bad_json (c_bad)\n\n> first line *(… 34 chars total)*\n\n",
        &format!(
            "## Tool · null_json (c_null)\n\n> {}… *(… 250 chars total)*\n\n",
            "a".repeat(199)
        ),
        "## Tool · arr_json (c_arr)\n\n> *(empty output)*\n\n",
        "## Tool · num_json (c_num)\n\n> exact short\n\n",
    ] {
        assert!(md.contains(want), "missing {want:?} in:\n{md}");
    }
    assert!(
        !md.contains("second line"),
        "later lines of tool output must be folded:\n{md}"
    );
    assert!(
        !md.contains("- **empty_str** ·"),
        "empty args must not render args segment:\n{md}"
    );
    assert!(
        !md.contains("- **ws_str** ·"),
        "whitespace-only args must not render args segment:\n{md}"
    );
}

#[test]
fn render_structured_tool_args_exact_fixture() {
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "20260121-103045-0123456789abcdef".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "deepseek-chat".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 2,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![Message {
            role: "assistant".to_string(),
            tool_calls: vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "tool_a".to_string(),
                    arguments: r#"{"string":"原文","number":42,"bool":true}"#.to_string(),
                    ..Default::default()
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "tool_b".to_string(),
                    arguments: r#"{"object":{"b":2,"a":1},"null":null,"array":["a","b"]}"#
                        .to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
    };

    let expected = concat!(
        "# arbitrate session 20260121-103045-0123456789abcdef\n\n",
        "- **Model**: deepseek-chat\n",
        "- **Created**: 1970-01-01T00:00:00Z\n",
        "- **Updated**: 1970-01-01T00:00:00Z\n",
        "- **Turns**: 1 · **Tool calls**: 2\n",
        "\n",
        "---\n\n",
        "## Assistant\n\n",
        "- **tool_a** · `bool=true number=42 string=原文`\n",
        "- **tool_b** · `array=[\"a\",\"b\"] null=null object={\"a\":1,\"b\":2}`\n",
        "\n",
    );
    assert_eq!(render(&sess), expected);
}

#[test]
fn render_tool_args_line_breaks_exact_fixture() {
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "20260121-103045-0123456789abcdef".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 3,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![Message {
            role: "assistant".to_string(),
            tool_calls: vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "object_args".to_string(),
                    arguments: r#"{"z":0,"b0":1,"b\ra\n":"乙\r\n丙\n丁\r戊"}"#.to_string(),
                    ..Default::default()
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "raw_args".to_string(),
                    arguments: "  raw\r\nnext\nlast\rfin  ".to_string(),
                    ..Default::default()
                },
                ToolCall {
                    id: "c3".to_string(),
                    name: "array_args".to_string(),
                    arguments: "  [\r\n  1\r\n]  ".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
    };

    let md = render(&sess);
    let expected_block = concat!(
        "- **object_args** · `b\\ra\\n=乙\\r\\n丙\\n丁\\r戊 b0=1 z=0`\n",
        "- **raw_args** · `raw\\r\\nnext\\nlast\\rfin`\n",
        "- **array_args** · `[\\r\\n  1\\r\\n]`\n",
    );
    assert!(
        md.contains(expected_block),
        "expected exact 3-line block:\n{expected_block}\ngot:\n{md}"
    );
}

#[test]
fn render_argument_folding_bounds() {
    let long = "x".repeat(500);
    let decoded_57_crlf = format!(r#"{{"k":"{}\r\n尾"}}"#, "字".repeat(57));
    let raw_157_crlf = format!("{}\r\n尾", "字".repeat(157));
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "20260121-103045-0123456789abcdef".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 3,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![Message {
            role: "assistant".to_string(),
            tool_calls: vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "bash".to_string(),
                    arguments: format!(r#"{{"command":"{long}","cwd":"/a","extra":1,"more":2}}"#),
                    ..Default::default()
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "val_escape".to_string(),
                    arguments: decoded_57_crlf,
                    ..Default::default()
                },
                ToolCall {
                    id: "c3".to_string(),
                    name: "raw_escape".to_string(),
                    arguments: raw_157_crlf,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
    };

    let md = render(&sess);
    let extract_summary = |name: &str| -> String {
        let prefix = format!("- **{name}** · `");
        let start = md.find(&prefix).expect("missing tool summary line") + prefix.len();
        let rest = &md[start..];
        let end = rest.find('`').expect("unterminated summary line");
        rest[..end].to_string()
    };

    let bash_summary = extract_summary("bash");
    assert!(
        bash_summary.contains("cwd=/a extra=1 …(+1 more)"),
        "expected 3 keys + (+1 more), got: {bash_summary:?}"
    );
    assert!(!bash_summary.contains(&long));
    assert!(bash_summary.chars().count() <= 160);

    let val_summary = extract_summary("val_escape");
    let expected_val = format!("k={}\\r…", "字".repeat(57));
    assert_eq!(val_summary, expected_val);
    assert_eq!(val_summary.strip_prefix("k=").unwrap().chars().count(), 60);

    let raw_summary = extract_summary("raw_escape");
    let expected_raw = format!("{}\\r…", "字".repeat(157));
    assert_eq!(raw_summary, expected_raw);
    assert_eq!(raw_summary.chars().count(), 160);
}

#[test]
fn render_image_and_file_placeholders_without_inlining() {
    let long_url = format!("https://example.com/{}", "p".repeat(130));
    let long_doc = format!("{}.pdf", "d".repeat(130));
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "20260121-103045-0123456789abcdef".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 0,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![
            Message {
                role: "user".to_string(),
                images: vec![
                    ImagePart {
                        asset: String::new(),
                        url: "data:image/png;base64,SECRET_PNG_PAYLOAD".to_string(),
                    },
                    ImagePart {
                        asset: String::new(),
                        url: "  \tDaTa:image/webp;base64,SECRET_WEBP_PAYLOAD".to_string(),
                    },
                    ImagePart {
                        asset: String::new(),
                        url: "data:,SECRET_RAW_PAYLOAD".to_string(),
                    },
                    ImagePart {
                        asset: String::new(),
                        url: "data:image/png;base64_NO_COMMA_SECRET".to_string(),
                    },
                    ImagePart {
                        asset: String::new(),
                        url: "data:bad mime,SECRET_BAD_MIME_PAYLOAD".to_string(),
                    },
                    ImagePart {
                        asset: "shot-20260121.png".to_string(),
                        url: "data:image/png;base64,IGNORED_WHEN_ASSET_SET".to_string(),
                    },
                    ImagePart {
                        asset: String::new(),
                        url: long_url.clone(),
                    },
                    ImagePart::default(),
                ],
                ..Default::default()
            },
            Message {
                role: "user".to_string(),
                files: vec![
                    FilePart {
                        asset: "spec-abcdef.pdf".to_string(),
                        file_id: "file_ignored".to_string(),
                        ..Default::default()
                    },
                    FilePart {
                        asset: String::new(),
                        file_id: "file_only_id".to_string(),
                        ..Default::default()
                    },
                    FilePart {
                        asset: long_doc.clone(),
                        ..Default::default()
                    },
                    FilePart::default(),
                ],
                ..Default::default()
            },
        ],
    };

    let md = render(&sess);
    for secret in [
        "SECRET_PNG_PAYLOAD",
        "SECRET_WEBP_PAYLOAD",
        "SECRET_RAW_PAYLOAD",
        "NO_COMMA_SECRET",
        "SECRET_BAD_MIME_PAYLOAD",
        "bad mime",
        "IGNORED_WHEN_ASSET_SET",
    ] {
        assert!(
            !md.contains(secret),
            "inline payload leaked {secret:?}:\n{md}"
        );
    }

    let expected_long_url: String = long_url.chars().take(119).chain(['…']).collect();
    let expected_long_doc: String = long_doc.chars().take(119).chain(['…']).collect();
    for want in [
        "*[image: (inline data: image/png)]*\n\n",
        "*[image: (inline data: image/webp)]*\n\n",
        "*[image: (inline data)]*\n\n",
        "*[image: shot-20260121.png]*\n\n",
        &format!("*[image: {expected_long_url}]*\n\n"),
        "*[image: (unnamed)]*\n\n",
        "*[file: spec-abcdef.pdf]*\n\n",
        "*[file: file_only_id]*\n\n",
        &format!("*[file: {expected_long_doc}]*\n\n"),
        "*[file: (unnamed)]*\n\n",
    ] {
        assert!(md.contains(want), "missing {want:?} in:\n{md}");
    }
    assert!(
        !md.contains("*(empty)*"),
        "user message with attachments must not render *(empty)*:\n{md}"
    );
}

#[test]
fn render_empty_and_none_session() {
    assert_eq!(render_opt(None), "");

    let empty_sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "empty-1".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "deepseek-flash".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 0,
        tool_calls: 0,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: Vec::new(),
    };
    let md_empty = render(&empty_sess);
    assert_eq!(render_opt(Some(&empty_sess)), md_empty);
    assert!(md_empty.contains("# arbitrate session empty-1\n\n"));
    assert!(!md_empty.contains("---"));
    assert!(!md_empty.contains("## "));

    let mut with_empty_turns = empty_sess;
    with_empty_turns.messages = vec![
        Message {
            role: "user".to_string(),
            ..Default::default()
        },
        Message {
            role: "assistant".to_string(),
            ..Default::default()
        },
    ];
    let md_turns = render(&with_empty_turns);
    assert!(md_turns.contains("## User\n\n*(empty)*\n\n"));
    assert!(md_turns.contains("## Assistant\n\n*(empty)*\n\n"));
}

#[test]
fn render_is_deterministic_and_omits_predicted_next() {
    let mut sess = sample_session();
    sess.messages.push(Message {
        role: "assistant".to_string(),
        content: "Final answer.".to_string(),
        predicted_next: "SECRET_PREDICTED_NEXT_SHOULD_NOT_APPEAR".to_string(),
        ..Default::default()
    });
    sess.messages.push(Message {
        role: "assistant".to_string(),
        predicted_next: "ANOTHER_PREDICTED_NEXT".to_string(),
        ..Default::default()
    });

    let a = render(&sess);
    let b = render(&sess);
    assert_eq!(a, b);
    assert!(!a.contains("SECRET_PREDICTED_NEXT_SHOULD_NOT_APPEAR"));
    assert!(!a.contains("ANOTHER_PREDICTED_NEXT"));
}

#[test]
fn render_truncation_is_unicode_char_safe() {
    let arg_val = format!("{}{}", "测".repeat(45), "🦀".repeat(30)); // 75 chars
    let tool_out = format!("{}{}", "试".repeat(150), "🚀".repeat(100)); // 250 chars
    let img_ref = format!("{}{}", "图".repeat(80), "🎨".repeat(60)); // 140 chars
    let doc_ref = format!("{}{}", "文".repeat(80), "📄".repeat(60)); // 140 chars
    let raw_args = format!("{}{}", "参".repeat(100), "🧪".repeat(80)); // 180 chars

    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "unicode-1".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 2,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![
            Message {
                role: "user".to_string(),
                images: vec![ImagePart {
                    asset: img_ref.clone(),
                    url: String::new(),
                }],
                files: vec![FilePart {
                    asset: doc_ref.clone(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            Message {
                role: "assistant".to_string(),
                tool_calls: vec![
                    ToolCall {
                        id: "c1".to_string(),
                        name: "u_obj".to_string(),
                        arguments: format!(r#"{{"k":"{arg_val}"}}"#),
                        ..Default::default()
                    },
                    ToolCall {
                        id: "c2".to_string(),
                        name: "u_raw".to_string(),
                        arguments: raw_args.clone(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: "c1".to_string(),
                content: tool_out.clone(),
                ..Default::default()
            },
        ],
    };

    let md = render(&sess);
    assert!(!md.contains('\u{FFFD}'));

    let expected_val: String = arg_val.chars().take(59).chain(['…']).collect();
    let expected_raw: String = raw_args.chars().take(159).chain(['…']).collect();
    let expected_out: String = tool_out.chars().take(199).chain(['…']).collect();
    let expected_img: String = img_ref.chars().take(119).chain(['…']).collect();
    let expected_doc: String = doc_ref.chars().take(119).chain(['…']).collect();

    assert!(md.contains(&format!("- **u_obj** · `k={expected_val}`\n")));
    assert!(md.contains(&format!("- **u_raw** · `{expected_raw}`\n")));
    assert!(md.contains(&format!("> {expected_out} *(… 250 chars total)*\n\n")));
    assert!(md.contains(&format!("*[image: {expected_img}]*\n\n")));
    assert!(md.contains(&format!("*[file: {expected_doc}]*\n\n")));
}

#[test]
fn render_unresolvable_tool_name_falls_back_to_tool() {
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "orphan-tool".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 0,
        tool_calls: 0,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![
            Message {
                role: "tool".to_string(),
                tool_call_id: "orphan-1".to_string(),
                content: "stray".to_string(),
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                content: "no-id".to_string(),
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                name: "explicit_tool".to_string(),
                tool_call_id: "orphan-2".to_string(),
                content: "named".to_string(),
                ..Default::default()
            },
        ],
    };

    let md = render(&sess);
    assert!(md.contains("## Tool · tool (orphan-1)\n\n> stray\n\n"));
    assert!(md.contains("## Tool · tool\n\n> no-id\n\n"));
    assert!(md.contains("## Tool · explicit_tool (orphan-2)\n\n> named\n\n"));
}

#[test]
fn render_thinking_fence_escapes_nested_backticks() {
    let sess = Session {
        schema_version: SCHEMA_VERSION,
        id: "fence-test".to_string(),
        created_at: 0,
        updated_at: 0,
        model: "m".to_string(),
        yolo: false,
        plan: false,
        goal: String::new(),
        cwd: String::new(),
        system_prompt: String::new(),
        turns: 1,
        tool_calls: 0,
        usage: Usage::default(),
        cumulative_cost_usd: 0.0,
        committed_message_count: 0,
        parent_id: String::new(),
        effort: String::new(),
        tools: Vec::new(),
        messages: vec![
            Message {
                role: "assistant".to_string(),
                reasoning_content: "outer\n```\ninner fence\n```\ndone".to_string(),
                ..Default::default()
            },
            Message {
                role: "assistant".to_string(),
                reasoning_content: "deeper\n````\nfour ticks\n````\ndone".to_string(),
                ..Default::default()
            },
        ],
    };

    let md = render(&sess);
    assert!(
        md.contains("````thinking\nouter\n```\ninner fence\n```\ndone\n````\n\n"),
        "3-tick fence not escaped to 4 ticks:\n{md}"
    );
    assert!(
        md.contains("`````thinking\ndeeper\n````\nfour ticks\n````\ndone\n`````\n\n"),
        "4-tick fence not escaped to 5 ticks:\n{md}"
    );
}
