mod support;

use arbitrate::cli::{
    acp::{
        ACP_RAW_CAP, acp_model_menu, acp_raw_value, acp_tool_content, acp_tool_kind,
        acp_tool_locations, acp_tool_title, acp_truncate, acp_update, build_acp_prompt,
        image_ext_for_mime, run_io,
    },
    args::Flags,
    headless::{Host, start_acp_runtime},
    provider::BuiltProvider,
};
use arbitrate_agent::{Event, Lane, fileroute::Router};
use arbitrate_core::{
    config::{self, Config},
    paths::{Paths, canonical_project_root, project_id},
    pricing::{MODEL_GLM_53, MODEL_V41_FLASH},
    types::{Message, Usage},
};
use arbitrate_llm::{
    ChatRequest, Event as LlmEvent, Provider, ProviderError, ProviderFuture, ToolCall, TurnDone,
    opencatalog::Row as CatalogRow,
};
use arbitrate_state::session::{Session, Store};
use arbitrate_surfaces::acp::server::{ContentBlock, PromptParams};
use arbitrate_tools::{
    cancel::{CancelSource, ExecContext},
    routines::{
        job::{Job, NotifyPolicy, Status},
        schedule::Schedule,
        store::{CreateOptions, Store as RoutineStore},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader as StdBufReader, Write as _},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{
    TempRoot, isolated_command,
    mock_http::{MockHttp, Reply},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
};

static CWD_LOCK: Mutex<()> = Mutex::new(());

struct CwdGuard(PathBuf);
impl CwdGuard {
    fn capture() -> Self {
        Self(std::env::current_dir().expect("current_dir"))
    }
}
impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

fn stub_env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |k: &str| map.get(k).cloned()
}

struct ScriptedProvider {
    name: &'static str,
    reply: String,
    fail_with: Option<String>,
}

impl Provider for ScriptedProvider {
    fn chat_stream<'a>(
        &'a self,
        _req: &'a ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        let reply = self.reply.clone();
        let fail_with = self.fail_with.clone();
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(8);
            if let Some(err) = fail_with {
                let _ = tx
                    .send(LlmEvent::ErrorEvent(ProviderError::RequestConfig(err)))
                    .await;
            } else {
                let _ = tx.send(LlmEvent::TextDelta(reply)).await;
                let _ = tx
                    .send(LlmEvent::TurnDone(TurnDone {
                        finish_reason: "stop".to_owned(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                    }))
                    .await;
            }
            Ok(rx)
        })
    }

    fn name(&self) -> &str {
        self.name
    }
}

#[test]
fn acp_update_mapping_and_dropped_events() {
    let cwd = std::env::temp_dir().join("proj");
    let map = |ev: Event| {
        let u = acp_update("s1", &cwd, &ev).expect("expected update");
        assert_eq!(u.session_id, "s1");
        u.update
    };

    // Message chunk.
    let m = map(Event::MessageDelta {
        delta: "hello".into(),
        reasoning: false,
    });
    assert_eq!(m["sessionUpdate"], "agent_message_chunk");
    assert_eq!(m["content"]["text"], "hello");

    // Reasoning rides the thought channel.
    let m = map(Event::MessageDelta {
        delta: "hmm…".into(),
        reasoning: true,
    });
    assert_eq!(m["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(m["content"]["text"], "hmm…");

    // Think tool CoT & answer stream ride the thought channel.
    let m = map(Event::ToolDelta {
        call_id: "c9".into(),
        name: "think".into(),
        delta: "step 1…".into(),
        reasoning: true,
    });
    assert_eq!(m["sessionUpdate"], "agent_thought_chunk");
    let m = map(Event::ToolDelta {
        call_id: "c9".into(),
        name: "think".into(),
        delta: "the answer is…".into(),
        reasoning: false,
    });
    assert_eq!(m["sessionUpdate"], "agent_thought_chunk");

    // Tool call start.
    let ts = map(Event::ToolExecStart {
        call_id: "c1".into(),
        name: "bash".into(),
        args: r#"{"command":"cargo test --locked"}"#.into(),
    });
    assert_eq!(ts["sessionUpdate"], "tool_call");
    assert_eq!(ts["toolCallId"], "c1");
    assert_eq!(ts["status"], "in_progress");
    assert_eq!(ts["name"], "bash");
    assert_eq!(ts["kind"], "execute");
    assert_eq!(ts["title"], "bash cargo test --locked");
    assert_eq!(ts["rawInput"]["command"], "cargo test --locked");
    assert!(ts.get("locations").is_none());

    // Tool call end (success + failure). Never emits text content blocks.
    let te_ok = map(Event::ToolExecEnd {
        call_id: "c1".into(),
        name: "bash".into(),
        args: r#"{"command":"ls"}"#.into(),
        result: "ok".into(),
        err: None,
    });
    assert_eq!(te_ok["sessionUpdate"], "tool_call_update");
    assert_eq!(te_ok["status"], "completed");
    assert_eq!(te_ok["rawOutput"], "ok");
    assert!(te_ok.get("content").is_none());

    let te_err = map(Event::ToolExecEnd {
        call_id: "c2".into(),
        name: "read".into(),
        args: String::new(),
        result: String::new(),
        err: Some("boom".into()),
    });
    assert_eq!(te_err["status"], "failed");
    assert_eq!(te_err["rawOutput"], "boom");

    // Bookkeeping events are dropped.
    for ev in [
        Event::TurnStart { index: 0 },
        Event::TurnEnd {
            index: 0,
            tool_calls: 0,
            usage: Usage::default(),
        },
        Event::AgentStart,
    ] {
        assert!(acp_update("s", &cwd, &ev).is_none(), "{ev:?} must drop");
    }
}

#[test]
fn acp_tool_title_raw_value_kind_locations_content_and_truncate() {
    // Title cases including >80-byte ASCII and >80-byte multi-byte UTF-8.
    let long_ascii = "x".repeat(100);
    let want_ascii = format!("bash {}…", "x".repeat(80));
    for (name, args, want) in [
        ("read", r#"{"path":"notes.txt"}"#, "read notes.txt"),
        (
            "edit",
            r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
            "edit a.rs",
        ),
        (
            "bash",
            r#"{"command":"cargo test --locked"}"#,
            "bash cargo test --locked",
        ),
        (
            "think",
            r#"{"task":"plan the migration"}"#,
            "think plan the migration",
        ),
        ("grep", r#"{"pattern":"foo","path":"."}"#, "grep foo"),
        ("bash", "{bad json", "bash"),
        ("memory_observe", "{}", "memory_observe"),
        ("read", r#"{"offset":5}"#, "read"),
        (
            "bash",
            &format!(r#"{{"command":"{long_ascii}"}}"#),
            want_ascii.as_str(),
        ),
    ] {
        assert_eq!(acp_tool_title(name, args), want, "{name} {args}");
    }
    let long_cjk = "界".repeat(40); // 120 bytes > 80
    let title_cjk = acp_tool_title("bash", &format!(r#"{{"command":"{long_cjk}"}}"#));
    assert!(title_cjk.ends_with('…'));
    assert!(title_cjk.starts_with("bash "));

    // Raw value parsing.
    assert_eq!(acp_raw_value(r#"{"a":1}"#)["a"], 1);
    assert!(acp_raw_value("[1,2]").is_array());
    assert_eq!(
        acp_raw_value("plain text"),
        Value::String("plain text".into())
    );
    assert!(acp_raw_value(r#"{"a":1"#).is_string());

    // Tool kinds.
    for (name, want) in [
        ("read", "read"),
        ("list_dir", "read"),
        ("references", "read"),
        ("grep", "search"),
        ("edit", "edit"),
        ("write", "edit"),
        ("fim_complete", "edit"),
        ("bash", "execute"),
        ("git", "execute"),
        ("monitor", "execute"),
        ("think", "think"),
        ("plan", "think"),
        ("propose", "think"),
        ("webfetch", "fetch"),
        ("memory_observe", "other"),
        ("agent", "other"),
        ("totally-new-tool", "other"),
    ] {
        assert_eq!(acp_tool_kind(name), want, "{name}");
    }

    // Platform-independent absolute paths for locations (Windows-safe).
    let base = std::env::temp_dir().join("acp-loc-proj");
    let locs = acp_tool_locations(r#"{"path":"src/cli/acp.rs","offset":12}"#, &base).unwrap();
    assert_eq!(locs.len(), 1);
    assert_eq!(
        locs[0]["path"],
        base.join("src/cli/acp.rs").to_string_lossy().as_ref()
    );
    assert_eq!(locs[0]["line"], 12);

    let abs_file = std::env::temp_dir().join("abs-x.rs");
    let abs_json = json!({"path": abs_file.to_string_lossy()}).to_string();
    let locs = acp_tool_locations(&abs_json, &base).unwrap();
    assert_eq!(locs[0]["path"], abs_file.to_string_lossy().as_ref());
    assert!(locs[0].get("line").is_none());

    let zero_off_json = json!({"path": abs_file.to_string_lossy(), "offset": 0}).to_string();
    let locs = acp_tool_locations(&zero_off_json, &base).unwrap();
    assert!(locs[0].get("line").is_none());

    assert!(acp_tool_locations(r#"{"command":"ls"}"#, &base).is_none());
    assert!(acp_tool_locations("{not json", &base).is_none());
    assert!(acp_tool_locations("", &base).is_none());

    // Tool content: ONLY edit success emits a diff block.
    let diff = acp_tool_content(
        "edit",
        r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
        "ok",
        None,
    )
    .unwrap();
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0]["type"], "diff");
    assert_eq!(diff[0]["path"], "a.rs");
    assert_eq!(diff[0]["oldText"], "x");
    assert_eq!(diff[0]["newText"], "y");

    assert!(
        acp_tool_content(
            "edit",
            r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
            "",
            Some("denied")
        )
        .is_none()
    );
    assert!(acp_tool_content("edit", "{bad", "done", None).is_none());
    assert!(acp_tool_content("read", r#"{"path":"x"}"#, "contents", None).is_none());
    assert!(acp_tool_content("read", r#"{"path":"x"}"#, "", None).is_none());

    // Truncate: multi-byte safe + marker.
    let long = "界".repeat(ACP_RAW_CAP);
    let truncated = acp_truncate(&long, ACP_RAW_CAP);
    assert!(truncated.ends_with("…[truncated]"));
    assert_eq!(acp_truncate("short", ACP_RAW_CAP), "short");
}

#[test]
fn image_ext_for_mime_handles_supported_and_unknown_types() {
    for (mime, want) in [
        ("image/png", ".png"),
        ("image/jpeg", ".jpg"),
        ("image/jpg", ".jpg"),
        ("IMAGE/PNG", ".png"),
        (" image/webp ", ".webp"),
        ("image/gif", ".gif"),
        ("image/bmp", ".bmp"),
        ("image/tiff", ".tiff"),
        ("image/heic", ".heic"),
        ("text/plain", ""),
        ("", ""),
    ] {
        assert_eq!(image_ext_for_mime(mime), want, "{mime}");
    }
}

#[tokio::test]
async fn build_acp_prompt_routes_images_pure_images_nosave_and_file_refs() {
    let root = TempRoot::new("acp-prompt");
    let assets_dir = root.path.join("assets");
    let doc = root.path.join("report.pdf");
    std::fs::write(&doc, b"%PDF-1.4").unwrap();

    let (_src, cancel) = CancelSource::new();
    let froute = Router::new(root.path.clone(), None, None, None);
    let png = STANDARD.encode(b"fake png bytes");

    let txt = |s: &str| ContentBlock {
        block_type: "text".into(),
        text: s.into(),
        ..Default::default()
    };
    let img = |data: &str, mime: &str| ContentBlock {
        block_type: "image".into(),
        data: data.into(),
        mime_type: mime.into(),
        ..Default::default()
    };

    // Text-only.
    let (got, parts, files) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt("hi")],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert_eq!(got, "hi");
    assert!(parts.is_empty() && files.is_empty());

    // Text + image on vision model stores asset.
    let (got, parts, _) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt("what is this"), img(&png, "image/png")],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert!(got.contains("what is this"));
    assert!(got.contains("[image: pasted-image.png — attached natively"));
    assert_eq!(parts.len(), 1);
    assert!(parts[0].asset.ends_with(".png"));
    assert!(assets_dir.join(&parts[0].asset).is_file());

    // Pure image prompt (no text blocks) has NO leading "\n\n".
    let (got, parts, _) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![img(&png, "image/png")],
        },
        None, // --no-save inline path
        &froute,
    )
    .await;
    assert!(
        got.starts_with("[image: pasted-image.png — attached natively"),
        "{got:?}"
    );
    assert_eq!(parts.len(), 1);
    assert!(parts[0].url.starts_with("data:image/png;base64,"));

    // Non-vision model emits switch note, 0 parts.
    let (got, parts, _) = build_acp_prompt(
        &cancel,
        "deepseek-v4-pro",
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt("look"), img(&png, "image/png")],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert!(got.contains("[image: pasted-image.png — 当前模型不支持图片输入"));
    assert!(parts.is_empty());

    // Corrupt base64 skipped.
    let (got, parts, _) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt("keep"), img("!!!not-base64!!!", "image/png")],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert_eq!(got, "keep");
    assert!(parts.is_empty());

    // Non-image MIME skipped.
    let (got, parts, _) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt("keep"), img(&png, "application/pdf")],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert_eq!(got, "keep");
    assert!(parts.is_empty());

    // Unsupported image extension (image/bmp) degrades in-band with 0 parts.
    let (got, parts, _) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt("keep"), img(&png, "image/bmp")],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert!(got.contains("[image: pasted-image.bmp — 入库失败"), "{got}");
    assert!(parts.is_empty());

    // File ref routed through fileroute (no DeepSeek client -> lane note).
    let prompt_text = format!("read @{}", doc.display());
    let (got, imgs, files) = build_acp_prompt(
        &cancel,
        MODEL_V41_FLASH,
        &PromptParams {
            session_id: "s".into(),
            prompt: vec![txt(&prompt_text)],
        },
        Some(&assets_dir),
        &froute,
    )
    .await;
    assert!(got.starts_with(&prompt_text), "{got}");
    assert!(
        got.contains("[file: report.pdf — 文件输入需 DeepSeek 车道"),
        "{got}"
    );
    assert!(imgs.is_empty() && files.is_empty());
}

#[test]
fn acp_model_menu_keys_dual_provider_disambiguation_freeform_and_opencatalog() {
    let mut cfg = Config::default();
    config::set_key(&mut cfg, "deepseek", "k");
    config::set_key(&mut cfg, "glm", "k");
    let empty_env = stub_env(&[]);

    // Two keyed providers: deepseek + glm.
    let menu = acp_model_menu(None, MODEL_V41_FLASH, &cfg, &empty_env, None).unwrap();
    assert_eq!(menu.len(), 1);
    assert_eq!(menu[0].id, "model");
    assert_eq!(menu[0].kind, "select");
    assert_eq!(menu[0].category, "model");
    assert_eq!(menu[0].options.len(), 2);
    assert_eq!(menu[0].current_value, "deepseek:deepseek-flash");

    // Startup on glm follows current.
    let menu = acp_model_menu(Some("glm"), MODEL_GLM_53, &cfg, &empty_env, None).unwrap();
    assert_eq!(menu[0].current_value, "glm:glm-5.3");

    // Freeform startup model yields None.
    assert!(acp_model_menu(Some("deepseek"), "deepseek-v4-pro", &cfg, &empty_env, None).is_none());

    // Dual key glm + opencode: starting on glm must NOT be overwritten by opencode's glm-5.3 row,
    // and starting on deepseek with freeform deepseek-v4-pro must NOT match opencode's row.
    config::set_key(&mut cfg, "opencode", "k");
    let menu = acp_model_menu(Some("glm"), MODEL_GLM_53, &cfg, &empty_env, None).unwrap();
    assert_eq!(menu[0].current_value, "glm:glm-5.3");
    assert!(acp_model_menu(Some("deepseek"), "deepseek-v4-pro", &cfg, &empty_env, None).is_none());

    // Refreshed OpenCode catalogue rows replace compiled baseline.
    let live_rows = vec![CatalogRow {
        id: "custom-go-model".into(),
        label: "1M ctx".into(),
    }];
    let menu = acp_model_menu(
        Some("opencode"),
        "custom-go-model",
        &cfg,
        &empty_env,
        Some(&live_rows),
    )
    .unwrap();
    assert_eq!(menu[0].current_value, "opencode:custom-go-model");
    assert!(menu[0].options.iter().any(
        |o| o.value == "opencode:custom-go-model" && o.name == "custom-go-model (OpenCode Go)"
    ));
    // Removed model no longer present -> None.
    assert!(
        acp_model_menu(
            Some("opencode"),
            "deepseek-v4.1-flash",
            &cfg,
            &empty_env,
            Some(&live_rows)
        )
        .is_none()
    );
}

#[tokio::test]
async fn acp_run_io_anchors_runtime_to_target_project_handles_resume_error_event_and_idle_cancel() {
    let _lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TempRoot::new("acp-run-io");
    let dir_a = root.path.join("startup-empty");
    let dir_b = root.path.join("target-proj");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let dir_a = canonical_project_root(&dir_a).unwrap();
    let dir_b = canonical_project_root(&dir_b).unwrap();

    // Place an untrusted project hooks.toml inside dir_b; even with Host.terminal = Some(true),
    // ACP must unconditionally keep builder.approve = None and never steal stdin.
    let hooks_dir = dir_b.join(".arbitrate");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    std::fs::write(
        hooks_dir.join("hooks.toml"),
        "[[hooks]]\nevent = \"pre_tool\"\ncommand = \"echo untrusted\"\n",
    )
    .unwrap();

    let _cwd = CwdGuard::capture();
    std::env::set_current_dir(&dir_a).unwrap();

    let home = root.path.join("home");
    let paths = Paths::from_root(&home);
    let mut cfg = Config::default();
    // In-memory keys ONLY (no config.json on disk) — proves lane_for honors `cfg`.
    config::set_key(&mut cfg, "openai", "k-openai");
    config::set_key(&mut cfg, "deepseek", "k-deepseek");

    // Pre-create a saved session whose model ("gpt-4o-mini") differs from built.model ("gpt-4o")
    // so we prove pending_resume.model takes precedence in configOptions.
    let store = Store::at(paths.sessions()).unwrap();
    let mut saved =
        Session::new("gpt-4o-mini", &dir_b.to_string_lossy(), "sys", false, false).unwrap();
    saved.messages.push(Message {
        role: "user".into(),
        content: "prior".into(),
        ..Message::default()
    });
    saved.committed_message_count = 1;
    let saved_id = saved.id.clone();
    drop(store.create(saved).unwrap());

    // Invalid -resume ID must fail immediately at startup before serving.
    {
        let bad_flags =
            Flags::parse(&["-resume".into(), "nonexistent-session".into(), "acp".into()]).unwrap();
        let (_cw, sr) = tokio::io::duplex(1024);
        let (sw, _cr) = tokio::io::duplex(1024);
        let (_cs, csig) = CancelSource::new();
        let bad_built = BuiltProvider {
            name: "openai",
            lane: Lane::Provider(Arc::new(ScriptedProvider {
                name: "OpenAI",
                reply: "unused".into(),
                fail_with: None,
            })),
            label: "OpenAI".into(),
            model: "gpt-4o",
            catalog_key: None,
        };
        let err = run_io(
            sr,
            sw,
            bad_flags,
            &paths,
            &cfg,
            bad_built,
            None,
            Host::default(),
            &csig,
            None,
        )
        .await
        .expect_err("bad -resume id must fail immediately at startup");
        assert!(err.contains("nonexistent-session"), "{err}");
    }

    let mut flags = Flags::parse(&["-resume".into(), saved_id.clone(), "acp".into()]).unwrap();
    // Leave flags.model empty to confirm pending_resume.model overrides built.model in configOptions.
    flags.model.clear();

    let built = BuiltProvider {
        name: "openai",
        lane: Lane::Provider(Arc::new(ScriptedProvider {
            name: "OpenAI",
            reply: "hello from target".into(),
            fail_with: None,
        })),
        label: "OpenAI".into(),
        model: "gpt-4o",
        catalog_key: None,
    };

    let host = Host {
        terminal: Some(true),
        ..Host::default()
    };

    let (mut client_w, server_r) = tokio::io::duplex(64 * 1024);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let mut client_r = BufReader::new(client_r);
    let (cancel_src, cancel_sig) = CancelSource::new();

    let log_path = root.path.join("acp-trace.log");
    let log_str = log_path.to_string_lossy().into_owned();
    let paths_task = Paths::from_root(&home);
    let cfg_task = cfg.clone();

    let server_task = tokio::spawn(async move {
        run_io(
            server_r,
            server_w,
            flags,
            &paths_task,
            &cfg_task,
            built,
            None,
            host,
            &cancel_sig,
            Some(&log_str),
        )
        .await
    });

    async fn send(w: &mut tokio::io::DuplexStream, v: Value) {
        let mut s = serde_json::to_vec(&v).unwrap();
        s.push(b'\n');
        w.write_all(&s).await.unwrap();
        w.flush().await.unwrap();
    }
    async fn recv(r: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), r.read_line(&mut line))
            .await
            .expect("read timeout")
            .unwrap();
        assert!(n > 0, "unexpected EOF");
        serde_json::from_str(line.trim()).unwrap()
    }

    // 1. Initialize.
    send(
        &mut client_w,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}),
    )
    .await;
    let init = recv(&mut client_r).await;
    assert_eq!(init["result"]["protocolVersion"], 1);
    assert_eq!(
        init["result"]["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );

    // 2. session/new into dir_b consumes pending_resume and reflects resumed model in menu.
    send(
        &mut client_w,
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd": dir_b.to_string_lossy()}}),
    )
    .await;
    let ns = recv(&mut client_r).await;
    assert!(ns.get("error").is_none(), "session/new error: {ns}");
    assert_eq!(ns["result"]["sessionId"], "target-proj");
    assert_eq!(
        ns["result"]["configOptions"][0]["currentValue"],
        "openai:gpt-4o-mini"
    );

    // 3. session/prompt streams agent_message_chunk then end_turn.
    send(
        &mut client_w,
        json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"session/prompt",
            "params":{"sessionId":"target-proj","prompt":[{"type":"text","text":"ping"}]}
        }),
    )
    .await;
    let mut saw_chunk = false;
    loop {
        let msg = recv(&mut client_r).await;
        if let Some(res) = msg.get("result") {
            assert_eq!(res["stopReason"], "end_turn");
            break;
        }
        if msg["method"] == "session/update"
            && msg["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        {
            assert_eq!(
                msg["params"]["update"]["content"]["text"],
                "hello from target"
            );
            saw_chunk = true;
        }
    }
    assert!(saw_chunk);

    // 3b. session/set_config_option through real run_io lane_for succeeds using in-memory `cfg`
    // even though no `config.json` file exists under `home`!
    assert!(!home.join(config::FILENAME).exists());
    send(
        &mut client_w,
        json!({
            "jsonrpc":"2.0",
            "id":31,
            "method":"session/set_config_option",
            "params":{"sessionId":"target-proj","configId":"model","value":"deepseek:deepseek-flash"}
        }),
    )
    .await;
    let sw1 = recv(&mut client_r).await;
    assert!(sw1.get("error").is_none(), "set_config_option error: {sw1}");
    assert_eq!(
        sw1["result"]["configOptions"][0]["currentValue"],
        "deepseek:deepseek-flash"
    );

    // 3c. Second session/new into dir_c does NOT re-consume pending_resume; creates a fresh session.
    let dir_c = root.path.join("second-proj");
    std::fs::create_dir_all(&dir_c).unwrap();
    let dir_c = canonical_project_root(&dir_c).unwrap();
    send(
        &mut client_w,
        json!({"jsonrpc":"2.0","id":32,"method":"session/new","params":{"cwd": dir_c.to_string_lossy()}}),
    )
    .await;
    let ns2 = recv(&mut client_r).await;
    assert!(
        ns2.get("error").is_none(),
        "second session/new error: {ns2}"
    );
    assert_eq!(ns2["result"]["sessionId"], "second-proj");

    // M5-R08 project-state ownership check: dir_b & dir_c have project state, dir_a NEVER created!
    let proj_a_dir = paths.projects().join(project_id(&dir_a));
    let proj_b_dir = paths.projects().join(project_id(&dir_b));
    let proj_c_dir = paths.projects().join(project_id(&dir_c));
    assert!(
        !proj_a_dir.exists(),
        "startup dir must NOT create project dir: {}",
        proj_a_dir.display()
    );
    assert!(
        proj_b_dir.exists(),
        "target dir must own project dir: {}",
        proj_b_dir.display()
    );
    assert!(
        proj_c_dir.exists(),
        "second target dir must own project dir: {}",
        proj_c_dir.display()
    );

    // 4. Cancel while idle (client_w still open): must return Ok(0) promptly.
    cancel_src.cancel();
    let code = tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("idle cancel must exit promptly without hanging")
        .unwrap()
        .unwrap();
    assert_eq!(code, 0);
    drop(client_w);

    // Verify both persisted sessions: resumed session keeps dir_b + prior history,
    // second session is brand new with cwd == dir_c and NO prior history.
    let (listed, errs) = store.list().unwrap();
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(listed.len(), 2, "expected resumed + fresh session");
    let fresh_info = listed
        .iter()
        .find(|info| info.id != saved_id)
        .expect("fresh second session");
    let fresh_loaded = store.load(&fresh_info.id).unwrap().session;
    assert_eq!(fresh_loaded.cwd, dir_c.to_string_lossy());
    assert!(
        !fresh_loaded.messages.iter().any(|m| m.content == "prior"),
        "second session/new must not inherit pending_resume history"
    );
    let resumed_loaded = store.load(&saved_id).unwrap().session;
    assert_eq!(resumed_loaded.cwd, dir_b.to_string_lossy());

    // Verify SEEK_ACP_LOG recorded start header + << / >> frames.
    let log_body = std::fs::read_to_string(&log_path).unwrap();
    assert!(log_body.contains("=== arbitrate acp start"), "{log_body}");
    assert!(log_body.contains("<< "), "{log_body}");
    assert!(log_body.contains(">> "), "{log_body}");

    // 5. Verify Event::ErrorEvent returns -32000 (not stopReason: "cancelled").
    let (mut cw2, sr2) = tokio::io::duplex(64 * 1024);
    let (sw2, cr2) = tokio::io::duplex(64 * 1024);
    let mut cr2 = BufReader::new(cr2);
    let (_csrc2, csig2) = CancelSource::new();
    let mut flags2 = Flags::parse(&["acp".into()]).unwrap();
    flags2.no_save = true;
    let built2 = BuiltProvider {
        name: "glm",
        lane: Lane::Provider(Arc::new(ScriptedProvider {
            name: "GLM",
            reply: String::new(),
            fail_with: Some("upstream 500".into()),
        })),
        label: "GLM".into(),
        model: MODEL_GLM_53,
        catalog_key: None,
    };
    let task2 = tokio::spawn(async move {
        run_io(
            sr2,
            sw2,
            flags2,
            &Paths::from_root(&home),
            &cfg,
            built2,
            None,
            Host::default(),
            &csig2,
            None,
        )
        .await
    });
    send(
        &mut cw2,
        json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd": dir_b.to_string_lossy()}}),
    )
    .await;
    let _ = recv(&mut cr2).await;
    send(
        &mut cw2,
        json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"target-proj","prompt":[{"type":"text","text":"trigger error"}]}}),
    )
    .await;
    let err_reply = recv(&mut cr2).await;
    assert_eq!(err_reply["error"]["code"], -32000, "got {err_reply}");
    assert!(
        err_reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("upstream 500"),
        "got {err_reply}"
    );
    drop(cw2);
    task2.await.unwrap().unwrap();
}

struct SubagentGuardProbeProvider;

impl Provider for SubagentGuardProbeProvider {
    fn chat_stream<'a>(
        &'a self,
        req: &'a ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        let tool_output = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "tool")
            .map(|m| m.content.clone());
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(8);
            if let Some(tool_msg) = tool_output {
                let _ = tx
                    .send(LlmEvent::TextDelta(format!(
                        "child saw tool output: {tool_msg}"
                    )))
                    .await;
                let _ = tx
                    .send(LlmEvent::TurnDone(TurnDone {
                        finish_reason: "stop".to_owned(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                    }))
                    .await;
            } else {
                let _ = tx
                    .send(LlmEvent::ToolCallDone(ToolCall {
                        id: "call-push-1".to_owned(),
                        name: "bash".to_owned(),
                        arguments: r#"{"command":"git push origin main"}"#.to_owned(),
                    }))
                    .await;
                let _ = tx
                    .send(LlmEvent::TurnDone(TurnDone {
                        finish_reason: "tool_calls".to_owned(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                    }))
                    .await;
            }
            Ok(rx)
        })
    }

    fn name(&self) -> &str {
        "GuardProbe"
    }
}

#[tokio::test]
async fn seek_acp_yolo_mounts_command_guard_on_both_parent_and_subagent_bash() {
    let root = TempRoot::new("acp-dual-guard");
    let project = canonical_project_root(&root.path).unwrap();
    let paths = Paths::from_root(root.path.join("home"));
    let (_src, cancel) = CancelSource::new();

    // Exercise the REAL production `start_acp_runtime` assembly with `acp_yolo = true`
    // and `base_flags.yolo = false` (matching `SEEK_ACP_YOLO=1` on `arbitrate acp`).
    let base_flags = Flags::parse(&["acp".into()]).unwrap();
    assert!(!base_flags.yolo);
    let (rt, _warnings) = start_acp_runtime(
        &base_flags,
        &paths,
        &Config::default(),
        &project,
        Lane::Provider(Arc::new(SubagentGuardProbeProvider)),
        "GuardProbe".into(),
        MODEL_GLM_53,
        true, // acp_yolo = true
        None,
        &Host::default(),
        &cancel,
    )
    .await
    .expect("start_acp_runtime under acp_yolo");

    // 1. Parent bash denies remote mutations (git push, gh api) while permitting local commands.
    let ctx = ExecContext::with_cancel(Arc::clone(rt.policy()), cancel.clone());
    let push_out = rt
        .tools
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"git push origin main"}"#)
        .await
        .expect("bash returns blocked notice");
    assert!(
        push_out.contains("[bash: blocked") && push_out.contains("does not push"),
        "parent bash must block git push; got: {push_out}"
    );
    let gh_out = rt
        .tools
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"gh api /user"}"#)
        .await
        .expect("bash returns blocked notice");
    assert!(
        gh_out.contains("[bash: blocked") && gh_out.contains("GitHub API"),
        "parent bash must block gh api; got: {gh_out}"
    );
    let local_out = rt
        .tools
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"echo acp-local-ok"}"#)
        .await
        .expect("parent bash must allow local non-remote command under acp_yolo");
    assert!(
        local_out.contains("acp-local-ok"),
        "local command output missing: {local_out}"
    );

    // 2. Spawned subagent bash ALSO enforces the no-remote command guard while keeping
    // ordinary subagent delegation active!
    let sub_out = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"probe guard","prompt":"try git push","subagent_type":"general-purpose"}"#,
        )
        .await
        .expect("subagent delegation must succeed under ACP yolo");
    assert!(
        sub_out.contains("does not push"),
        "subagent bash must also deny git push via command_guard; got: {sub_out}"
    );

    // 3. Parent system prompt reflects Mode: yolo.
    assert!(
        rt.agent
            .messages()
            .first()
            .is_some_and(|m| m.content.contains("yolo")),
        "system prompt should reflect Mode: yolo"
    );

    rt.shutdown().await;

    // 4. Persisted session metadata keeps yolo == false (`persisted_yolo = Some(flags.yolo)`).
    let store = Store::at(paths.sessions()).unwrap();
    let (sessions, errs) = store.list().unwrap();
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(sessions.len(), 1);
    let loaded = store.load(&sessions[0].id).unwrap().session;
    assert!(
        !loaded.yolo,
        "SEEK_ACP_YOLO=1 must NOT persist yolo=true into saved session header"
    );
}

#[tokio::test]
async fn subprocess_arbitrate_acp_e2e_stdio_log_and_no_cron_tick() {
    let root = TempRoot::new("acp-e2e");
    let startup_dir = root.path.join("startup");
    let target_dir = root.path.join("project-x");
    let home = root.path.join("home");
    std::fs::create_dir_all(&startup_dir).unwrap();
    std::fs::create_dir_all(&target_dir).unwrap();
    let target_dir = canonical_project_root(&target_dir).unwrap();

    // Seed an overdue cron job to prove `arbitrate acp` suppresses startup cron auto-tick.
    let paths = Paths::from_root(&home);
    let cron_store = RoutineStore::new(paths.cron_jobs());
    let job = Job {
        name: "overdue-acp-check".into(),
        schedule: Schedule::parse("@every 1m").unwrap(),
        prompt: "echo should-not-fire".into(),
        project_root: target_dir.to_string_lossy().into_owned(),
        created_at: 1,
        next_run_at: Some(1),
        last_run_at: None,
        last_run_id: String::new(),
        last_status: Status::Scheduled,
        last_error: String::new(),
        max_runs: 1,
        run_count: 0,
        yolo: false,
        notify: NotifyPolicy::Never,
        autopilot: false,
        goal: false,
    };
    cron_store.create(job, CreateOptions::default()).unwrap();

    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"pong-from-acp\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8}}\n\n",
        "data: [DONE]\n\n"
    );
    let mock = MockHttp::start(vec![Reply::Sse {
        chunks: vec![sse.to_owned()],
        delay_ms: 0,
    }]);
    let mock_url = format!("http://{}/chat/completions", mock.addr);
    let log_path = root.path.join("subprocess-acp.log");
    let custom_sessions = root.path.join("custom-sessions");

    let mut child = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &custom_sessions)
        .env("SEEK_ACP_PROVIDER", "glm")
        .env("GLM_API_KEY", "fixture-glm-key")
        .env("GLM_BASE_URL", &mock_url)
        .env("SEEK_ACP_LOG", &log_path)
        .current_dir(&startup_dir)
        .args(["acp", "--yolo"]) // trailing --yolo must be ignored cleanly
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn arbitrate acp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = StdBufReader::new(stdout);

    // Run blocking stdio conversation on a dedicated thread so tokio mock server keeps polling.
    let target_dir_io = target_dir.clone();
    let io_task = tokio::task::spawn_blocking(move || -> (Value, Value, bool, Value) {
        let mut send = |v: Value| {
            writeln!(stdin, "{v}").unwrap();
            stdin.flush().unwrap();
        };
        let mut read = || -> Value {
            let mut line = String::new();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF on arbitrate acp stdout");
            serde_json::from_str(line.trim()).unwrap()
        };

        send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
        let init = read();

        send(
            json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd": target_dir_io.to_string_lossy()}}),
        );
        let ns = read();

        send(json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"session/prompt",
            "params":{"sessionId":"project-x","prompt":[{"type":"text","text":"say pong"}]}
        }));
        let mut saw_update = false;
        let prompt_res = loop {
            let msg = read();
            if msg.get("result").is_some() {
                break msg;
            }
            if msg["method"] == "session/update"
                && msg["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                && msg["params"]["update"]["content"]["text"] == "pong-from-acp"
            {
                saw_update = true;
            }
        };

        // Close stdin -> clean EOF shutdown (exit 0).
        drop(stdin);
        (init, ns, saw_update, prompt_res)
    });

    let (init, ns, saw_update, prompt_res) = io_task.await.unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    assert_eq!(init["result"]["protocolVersion"], 1);
    assert_eq!(ns["result"]["sessionId"], "project-x");
    assert_eq!(
        ns["result"]["configOptions"][0]["currentValue"],
        "glm:glm-5.3"
    );
    assert!(saw_update, "expected streamed pong-from-acp chunk");
    assert_eq!(prompt_res["result"]["stopReason"], "end_turn");

    // Verify SEEK_ACP_LOG recorded trace and did not corrupt stdout.
    let log_text = std::fs::read_to_string(&log_path).unwrap();
    assert!(log_text.contains("=== arbitrate acp start"), "{log_text}");
    assert!(log_text.contains("<< "), "{log_text}");
    assert!(log_text.contains(">> "), "{log_text}");

    // Verify SEEK_SESSIONS_DIR override stored the session in `custom_sessions`
    // (NOT `<home>/sessions`), and that `arbitrate -resume <id> acp` finds it there.
    assert!(
        !paths.sessions().exists(),
        "default sessions dir must stay unused when SEEK_SESSIONS_DIR is set"
    );
    let custom_store = Store::at(&custom_sessions).unwrap();
    let (saved_sessions, errs) = custom_store.list().unwrap();
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(saved_sessions.len(), 1);
    let resumed_id = saved_sessions[0].id.clone();

    let mut resume_child = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &custom_sessions)
        .env("SEEK_ACP_PROVIDER", "glm")
        .env("GLM_API_KEY", "fixture-glm-key")
        .env("GLM_BASE_URL", &mock_url)
        .current_dir(&startup_dir)
        .args(["-resume", &resumed_id, "acp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn arbitrate -resume acp");
    {
        let mut r_in = resume_child.stdin.take().unwrap();
        writeln!(
            r_in,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd": target_dir.to_string_lossy()}})
        )
        .unwrap();
        r_in.flush().unwrap();
    }
    let resume_out = resume_child.wait_with_output().unwrap();
    assert_eq!(
        resume_out.status.code(),
        Some(0),
        "resume via SEEK_SESSIONS_DIR failed: stderr={}",
        String::from_utf8_lossy(&resume_out.stderr)
    );
    let resume_reply: Value =
        serde_json::from_str(String::from_utf8_lossy(&resume_out.stdout).trim()).unwrap();
    assert_eq!(resume_reply["result"]["sessionId"], "project-x");

    // Verify overdue cron job did NOT fire (run_count still 0).
    let jobs = cron_store.list().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].run_count, 0,
        "arbitrate acp must suppress startup cron auto-tick"
    );

    // Also verify non-ACP `-p` lane ignores SEEK_ACP_PROVIDER AND SEEK_ACP_YOLO:
    // (a) SEEK_ACP_PROVIDER=glm ignored when no DeepSeek key is set.
    let non_acp = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", root.path.join("home-non-acp"))
        .env("SEEK_ACP_PROVIDER", "glm")
        .env("SEEK_ACP_YOLO", "1")
        .current_dir(&startup_dir)
        .args(["-p", "hi"])
        .output()
        .unwrap();
    assert_eq!(non_acp.status.code(), Some(1));
    let non_acp_err = String::from_utf8(non_acp.stderr).unwrap();
    assert!(
        non_acp_err.contains("no DeepSeek API key"),
        "non-ACP lane must ignore SEEK_ACP_PROVIDER=glm; stderr={non_acp_err:?}"
    );

    // (b) SEEK_ACP_YOLO=1 ignored on `-provider=glm -p`: mutating bash tool call is
    // still denied by Preference::Deny!
    let sentinel = target_dir.join("should-not-exist.txt");
    let turn1_tool = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_deny_1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"echo leaked > should-not-exist.txt\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let turn2_done = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"tool-was-denied\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let deny_mock = MockHttp::start(vec![
        Reply::Sse {
            chunks: vec![turn1_tool.to_owned()],
            delay_ms: 0,
        },
        Reply::Sse {
            chunks: vec![turn2_done.to_owned()],
            delay_ms: 0,
        },
    ]);
    let deny_url = format!("http://{}/chat/completions", deny_mock.addr);
    let non_acp_yolo = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", root.path.join("home-non-acp-yolo"))
        .env("SEEK_ACP_YOLO", "1")
        .env("GLM_API_KEY", "fixture-glm-key")
        .env("GLM_BASE_URL", &deny_url)
        .current_dir(&target_dir)
        .args(["-provider=glm", "-no-save", "-p", "run bash"])
        .output()
        .unwrap();
    assert_eq!(
        non_acp_yolo.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&non_acp_yolo.stderr)
    );
    let recorded = deny_mock.requests.lock().unwrap();
    assert_eq!(recorded.len(), 2, "expected tool-call turn + final turn");
    let turn2_body: Value = serde_json::from_str(&recorded[1].body).unwrap();
    let tool_msg = turn2_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("tool result message in turn 2");
    let tool_text = tool_msg["content"].as_str().unwrap_or("");
    assert!(
        tool_text.starts_with("tool error: permission denied:"),
        "non-ACP `-p` must keep Preference::Deny even when SEEK_ACP_YOLO=1; got tool result: {tool_text:?}"
    );
    assert!(
        !sentinel.exists(),
        "mutating bash must NOT have executed under non-ACP `-p`"
    );
}

#[tokio::test]
async fn acp_run_io_failed_second_new_session_clears_active_and_restores_cwd() {
    let _lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TempRoot::new("acp-failed-second-new");
    let home = root.path.join("home");
    let proj1 = root.path.join("proj-first");
    let proj2 = root.path.join("proj-second");
    std::fs::create_dir_all(&proj1).unwrap();
    std::fs::create_dir_all(&proj2).unwrap();
    let proj1 = canonical_project_root(&proj1).unwrap();
    let proj2 = canonical_project_root(&proj2).unwrap();
    let _cwd_guard = CwdGuard::capture();

    let mut cfg = Config::default();
    config::set_key(&mut cfg, "glm", "k-glm");
    config::set_key(&mut cfg, "deepseek", "k-deepseek");

    let flags = Flags::parse(&["acp".into()]).unwrap();
    let built = BuiltProvider {
        name: "glm",
        lane: Lane::Provider(Arc::new(ScriptedProvider {
            name: "GLM",
            reply: "ok".into(),
            fail_with: None,
        })),
        label: "GLM".into(),
        model: MODEL_GLM_53,
        catalog_key: None,
    };

    let (mut cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let mut cr = BufReader::new(cr);
    let (_cs, csig) = CancelSource::new();
    let paths_task = Paths::from_root(&home);
    let cfg_task = cfg.clone();

    let srv_task = tokio::spawn(async move {
        run_io(
            sr,
            sw,
            flags,
            &paths_task,
            &cfg_task,
            built,
            None,
            Host::default(),
            &csig,
            None,
        )
        .await
    });

    async fn send(w: &mut tokio::io::DuplexStream, v: Value) {
        let mut s = serde_json::to_vec(&v).unwrap();
        s.push(b'\n');
        w.write_all(&s).await.unwrap();
        w.flush().await.unwrap();
    }
    async fn recv(r: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), r.read_line(&mut line))
            .await
            .expect("read timeout")
            .unwrap();
        assert!(n > 0, "unexpected EOF");
        serde_json::from_str(line.trim()).unwrap()
    }

    // 1. First session/new anchors to proj1 cleanly.
    send(
        &mut cw,
        json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd": proj1.to_string_lossy()}}),
    )
    .await;
    let first = recv(&mut cr).await;
    assert_eq!(first["result"]["sessionId"], "proj-first");
    assert_eq!(
        canonical_project_root(&std::env::current_dir().unwrap()).unwrap(),
        proj1
    );

    // 2. Corrupt sessions store path so the second session/new passes anchor_session
    //    and fails in start_acp_runtime after tearing down the first active session.
    let sessions_path = Paths::from_root(&home).sessions();
    std::fs::remove_dir_all(&sessions_path).unwrap();
    std::fs::write(&sessions_path, b"not-a-dir").unwrap();

    send(
        &mut cw,
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd": proj2.to_string_lossy()}}),
    )
    .await;
    let second = recv(&mut cr).await;
    assert_eq!(second["error"]["code"], -32000, "{second}");
    assert_eq!(
        canonical_project_root(&std::env::current_dir().unwrap()).unwrap(),
        proj1,
        "failed second session/new must restore previous cwd"
    );

    // 3. Previously valid sessionId ("proj-first") must now be rejected by BOTH
    //    session/set_config_option and session/prompt.
    send(
        &mut cw,
        json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"session/set_config_option",
            "params":{"sessionId":"proj-first","configId":"model","value":"deepseek:deepseek-flash"}
        }),
    )
    .await;
    let set_err = recv(&mut cr).await;
    assert_eq!(set_err["error"]["code"], -32000, "{set_err}");

    send(
        &mut cw,
        json!({
            "jsonrpc":"2.0",
            "id":4,
            "method":"session/prompt",
            "params":{"sessionId":"proj-first","prompt":[{"type":"text","text":"hi"}]}
        }),
    )
    .await;
    let prompt_err = recv(&mut cr).await;
    assert_eq!(prompt_err["error"]["code"], -32000, "{prompt_err}");

    drop(cw);
    srv_task.await.unwrap().unwrap();
}
