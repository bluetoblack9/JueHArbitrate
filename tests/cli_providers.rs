#[path = "support/host.rs"]
mod host;
mod support;

use std::fs;
use std::process::{Command, Output};

use serde_json::{Value, json};
use support::{
    TempRoot,
    mock_http::{MockHttp, Recorded, Reply},
};

fn stream(events: &[Value], done: bool) -> Reply {
    let mut chunks: Vec<_> = events
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    if done {
        chunks.push("data: [DONE]\n\n".into());
    }
    Reply::Sse {
        chunks,
        delay_ms: 0,
    }
}

fn text() -> Reply {
    stream(
        &[json!({"choices":[{"delta":{"content":"fixture reply"},"finish_reason":"stop"}]})],
        true,
    )
}

fn response(provider: &str) -> Reply {
    match provider {
        "anthropic" => stream(
            &[
                json!({"type":"message_start","message":{"usage":{"input_tokens":3,"output_tokens":0}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fixture reply"}}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
                json!({"type":"message_stop"}),
            ],
            false,
        ),
        "gemini" => stream(
            &[json!({
                "candidates":[{"content":{"parts":[{"text":"fixture reply"}]},"finishReason":"STOP"}],
                "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":2}
            })],
            false,
        ),
        "deepseek" => stream(
            &[
                json!({"choices":[{"delta":{"reasoning_content":"fixture reasoning"},"finish_reason":null}]}),
                json!({"choices":[{"delta":{"content":"fixture reply"},"finish_reason":"stop"}]}),
            ],
            true,
        ),
        _ => text(),
    }
}

fn header<'a>(request: &'a Recorded, name: &str) -> Option<&'a [u8]> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_slice())
}

fn rows(output: &Output) -> Vec<Value> {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn all_provider_lanes_send_the_expected_wire_request() {
    for (provider, key, model, path, max_tokens) in [
        (
            "deepseek",
            "DEEPSEEK_API_KEY",
            "deepseek-flash",
            "/chat/completions",
            65_536,
        ),
        (
            "anthropic",
            "ANTHROPIC_API_KEY",
            "claude-sonnet-4-20250514",
            "/v1/messages",
            16_384,
        ),
        ("openai", "OPENAI_API_KEY", "gpt-4o", "/inference", 16_384),
        (
            "gemini",
            "GEMINI_API_KEY",
            "gemini-2.0-flash",
            "/v1beta/models/gemini-2.0-flash:streamGenerateContent",
            16_384,
        ),
        ("glm", "GLM_API_KEY", "glm-5.3", "/inference", 16_384),
        (
            "opencode",
            "OPENCODE_API_KEY",
            "deepseek-v4.1-flash",
            "/inference",
            16_384,
        ),
        ("compatible", "", "local-fixture", "/inference", 16_384),
    ] {
        let root = TempRoot::new(provider);
        let server = MockHttp::start(vec![response(provider)]);
        let base = format!("http://{}", server.addr);
        let endpoint = match provider {
            "deepseek" | "anthropic" | "gemini" => base,
            _ => format!("{base}/inference"),
        };
        let mut args = vec![
            "-provider",
            provider,
            "-p",
            "provider routing fixture",
            "-json",
            "-no-save",
            "-no-suggest",
        ];
        if provider == "compatible" {
            args.extend(["-base-url", &endpoint, "-model", model]);
        }
        let mut command = host::command(&root, &server, &args);
        command.env("TEST_ENDPOINT", &endpoint);
        if !key.is_empty() {
            command.env(key, "fixture-secret");
        }

        let events = rows(&command.output().unwrap());
        assert!(
            events.contains(&json!({"type":"text_delta","delta":"fixture reply"})),
            "{provider}: {events:?}"
        );
        assert_eq!(events[0]["type"], "agent_start");
        assert_eq!(events[0]["model"], model);
        assert_eq!(events.last().unwrap()["type"], "agent_end");
        if provider == "deepseek" {
            let reasoning = events
                .iter()
                .position(|row| {
                    row == &json!({
                        "type":"reasoning_delta", "delta":"fixture reasoning",
                    })
                })
                .expect("reasoning delta from DeepSeek");
            let answer = events
                .iter()
                .position(|row| row["type"] == "text_delta")
                .unwrap();
            assert!(reasoning < answer);
        }

        let requests = server.requests.lock().unwrap();
        let [request] = requests.as_slice() else {
            panic!("{provider} emitted {} requests", requests.len());
        };
        assert_eq!(request.method, "POST");
        assert_eq!(request.path.split('?').next(), Some(path), "{provider}");
        assert!(
            request.body.contains("provider routing fixture"),
            "{provider}"
        );
        let body: Value = serde_json::from_str(&request.body).unwrap();
        if provider == "gemini" {
            assert!(request.path.ends_with("?key=fixture-secret&alt=sse"));
            assert_eq!(body["generationConfig"]["maxOutputTokens"], max_tokens);
            assert_eq!(header(request, "authorization"), None);
        } else {
            assert_eq!(body["model"], model);
            assert_eq!(body["max_tokens"], max_tokens);
            match provider {
                "compatible" => assert_eq!(header(request, "authorization"), None),
                "anthropic" => {
                    assert_eq!(header(request, "authorization"), None);
                    assert_eq!(
                        header(request, "x-api-key"),
                        Some(b"fixture-secret".as_slice())
                    );
                }
                _ => assert_eq!(
                    header(request, "authorization"),
                    Some(b"Bearer fixture-secret".as_slice())
                ),
            }
        }
        assert!(!root.path.join("sessions").exists());
    }
}

#[test]
fn explicit_positive_token_limit_applies_to_specialized_and_generic_lanes() {
    for (provider, key) in [
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("openai", "OPENAI_API_KEY"),
    ] {
        let root = TempRoot::new("token-limit");
        let server = MockHttp::start(vec![response(provider)]);
        let mut command = host::command(
            &root,
            &server,
            &[
                "-provider",
                provider,
                "-max-tokens",
                "2345",
                "-p",
                "token limit",
                "-json",
                "-no-save",
                "-no-suggest",
            ],
        );
        command.env(key, "fixture-secret");
        rows(&command.output().unwrap());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let body: Value = serde_json::from_str(&requests[0].body).unwrap();
        assert_eq!(body["max_tokens"], 2345, "{provider}");
    }
}

#[test]
fn opencode_session_header_is_stable_across_tool_rounds_with_or_without_storage() {
    for no_save in [false, true] {
        let root = TempRoot::new("opencode-session");
        fs::write(
            root.project("cwd").join("fixture.txt"),
            "read fixture contents\n",
        )
        .unwrap();
        let first_turn = stream(
            &[json!({
                "choices":[{"delta":{"tool_calls":[{
                    "index":0,"id":"read-fixture","type":"function",
                    "function":{"name":"read","arguments":"{\"path\":\"fixture.txt\"}"}
                }]},"finish_reason":"tool_calls"}]
            })],
            true,
        );
        let server = MockHttp::start(vec![first_turn, text()]);
        let endpoint = format!("http://{}/complete", server.addr);
        let mut args = vec![
            "-provider",
            "opencode",
            "-base-url",
            &endpoint,
            "-p",
            "read fixture",
            "-json",
            "-tools",
            "read",
        ];
        if no_save {
            args.push("-no-save");
        }
        let out = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(root.project("cwd"))
            .args(args)
            .env_clear()
            .env("OPENCODE_API_KEY", "fixture-opencode")
            .env("SEEK_HOME", root.path.join("home"))
            .env("SEEK_SESSIONS_DIR", root.path.join("sessions"))
            .env("SEEK_OPENCODE_CATALOG", "0")
            .output()
            .unwrap();
        let events = rows(&out);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "{events:?}");
        assert_eq!(requests[0].path, "/complete");
        let first = header(&requests[0], "x-opencode-session").unwrap();
        assert!(!first.is_empty());
        assert_eq!(header(&requests[1], "x-opencode-session"), Some(first));
        assert!(requests[1].body.contains("read fixture contents"));
        let end = events.last().unwrap();
        assert_eq!(end["type"], "agent_end");
        if no_save {
            assert!(end.get("session_id").is_none());
            assert!(!root.path.join("sessions").exists());
            assert!(!root.path.join("home").exists());
        } else {
            let session = end["session_id"].as_str().unwrap();
            assert_eq!(first, session.as_bytes());
            assert!(
                root.path
                    .join("sessions")
                    .join(format!("{session}.jsonl"))
                    .exists()
            );
        }
    }
}

#[test]
fn glm_and_opencode_use_environment_then_config_then_flag_endpoint() {
    for (lane, key_var, endpoint_var) in [
        ("glm", "GLM_API_KEY", "GLM_BASE_URL"),
        ("opencode", "OPENCODE_API_KEY", "OPENCODE_BASE_URL"),
    ] {
        let root = TempRoot::new("endpoint-priority");
        let home = root.path.join("home");
        fs::create_dir(&home).unwrap();
        let server = MockHttp::start(vec![text(), text(), text()]);
        let base_url = format!("http://{}", server.addr);
        for (with_env, config_path) in [(true, "/config"), (false, "/config"), (false, "")] {
            let config_url = if config_path.is_empty() {
                String::new()
            } else {
                format!("{base_url}{config_path}")
            };
            fs::write(
                home.join("config.json"),
                json!({"providers":{lane:{"api_key":"config-key","base_url":config_url}}})
                    .to_string(),
            )
            .unwrap();
            let flag_url = format!("{base_url}/flag");
            let mut command = Command::new(env!("CARGO_BIN_EXE_arbitrate"));
            command
                .current_dir(root.project("cwd"))
                .env_clear()
                .env("SEEK_HOME", &home)
                .env("SEEK_OPENCODE_CATALOG", "0")
                .args([
                    "-provider",
                    lane,
                    "-base-url",
                    &flag_url,
                    "-p",
                    "endpoint precedence",
                    "-no-save",
                    "-json",
                ]);
            if with_env {
                command
                    .env(key_var, "env-key")
                    .env(endpoint_var, format!("{base_url}/env"));
            }
            rows(&command.output().unwrap());
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests
                .iter()
                .map(|request| request.path.as_str())
                .collect::<Vec<_>>(),
            ["/env", "/config", "/flag"],
        );
        assert_eq!(
            requests
                .iter()
                .map(|request| header(request, "authorization"))
                .collect::<Vec<_>>(),
            [
                Some(b"Bearer env-key".as_slice()),
                Some(b"Bearer config-key".as_slice()),
                Some(b"Bearer config-key".as_slice()),
            ],
        );
    }
}
