#[path = "support/host.rs"]
mod host;
mod support;
use std::process::Output;
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
};

fn run(root: &TempRoot, args: &[&str]) -> Output {
    support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(root.project("cwd"))
        .env("SEEK_HOME", root.path.join("home"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn no_key_never_prompts_or_creates_data() {
    let root = TempRoot::new("empty");
    let out = run(&root, &["-p", "hello", "-json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no DeepSeek API key"));
    assert!(out.stdout.is_empty());
    assert!(!root.path.join("home").exists());
}

#[test]
fn anonymous_server_receives_untrimmed_prompt_and_outputs_text_only() {
    let root = TempRoot::new("compatible");
    let server=MockHttp::start(vec![Reply::Sse{chunks:vec![
 "data: {\"choices\":[{\"delta\":{\"content\":\"hello world\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()],delay_ms:0}]);
    let out = run(
        &root,
        &[
            "--provider=compatible",
            "--base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "local",
            "-p",
            "  hello  ",
            "--no-save",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"hello world\n");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("--- arbitrate stats ---"));
    assert!(!err.contains("--resume to continue"));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body.contains("  hello  "));
    assert!(
        !requests[0]
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
    );
    assert!(!root.path.join("home").exists());
}

#[test]
fn empty_stdin_resume_leaves_session_file_untouched() {
    use arbitrate_core::types::{Message, ToolCall};
    use arbitrate_state::session::{Session, Store};
    use std::io::Write;
    use std::process::Stdio;

    let root = TempRoot::new("empty-stdin-resume");
    let sessions_dir = root.path.join("sessions");
    let store = Store::at(&sessions_dir).unwrap();
    let cwd = root.project("cwd");
    let sess = Session::new("local", &cwd.to_string_lossy(), "sys", false, false).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer
        .append_message(Message {
            role: "assistant".into(),
            tool_calls: vec![ToolCall {
                index: None,
                id: "orphan-1".into(),
                kind: "function".into(),
                name: "read".into(),
                arguments: "{}".into(),
            }],
            ..Default::default()
        })
        .unwrap();
    writer.save_atomic().unwrap();
    drop(writer);
    let jsonl = sessions_dir.join(format!("{id}.jsonl"));
    // Append an uncommitted tail line as well.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&jsonl)
        .unwrap();
    writeln!(file, r#"{{"role":"user","content":"uncommitted tail"}}"#).unwrap();
    drop(file);
    let before = std::fs::read(&jsonl).unwrap();

    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(&cwd)
        .env("SEEK_HOME", root.path.join("home"))
        .env("SEEK_SESSIONS_DIR", &sessions_dir)
        .args([
            "--provider=compatible",
            "--base-url=http://127.0.0.1:9/chat",
            "-resume",
            &id,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("empty prompt"),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(&jsonl).unwrap(), before);
}

#[test]
fn bare_interactive_wizard_gate_and_terminal_entry() {
    use std::io::Write;
    use std::process::Stdio;

    let server = MockHttp::start(vec![]);

    // 1. Malformed config.json skips the wizard and cannot supply a key.
    let root = TempRoot::new("tui-malformed");
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), b"{").unwrap();
    let out = host::command(&root, &server, &[])
        .env("TEST_TTY", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no DeepSeek API key"), "{err}");
    assert!(!err.contains("arbitrate setup"), "{err}");
    assert_eq!(std::fs::read(home.join("config.json")).unwrap(), b"{");

    // 2. --no-save, --provider, and existing env key all skip wizard.
    for (label, args, extra_env) in [
        ("no-save", vec!["--no-save"], None),
        ("provider", vec!["--provider=deepseek"], None),
        ("env-key", vec![], Some(("OPENAI_API_KEY", "sk-existing"))),
    ] {
        let root = TempRoot::new(&format!("tui-skip-{label}"));
        let mut cmd = host::command(&root, &server, &args);
        cmd.env("TEST_TTY", "1").stdin(Stdio::null());
        if let Some((k, v)) = extra_env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(if extra_env.is_some() { 0 } else { 1 }),
            "{label}"
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("arbitrate setup"), "{label}: {err}");
        if extra_env.is_some() {
            assert!(err.contains("arbitrate --resume"), "{err}");
        } else {
            assert!(err.contains("no DeepSeek API key"), "{err}");
            assert!(!root.path.join("home").exists(), "{label}");
        }
    }

    // 3. A clean TTY must start with the provider saved by the wizard.
    let root = TempRoot::new("tui-wizard-save");
    let mut child = host::command(&root, &server, &[])
        .env("TEST_TTY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"6\nglm-secret\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("arbitrate setup"), "{err}");
    assert!(err.contains("arbitrate --resume"), "{err}");
    let saved = arbitrate_core::config::load_from(&root.path.join("home/config.json")).unwrap();
    assert_eq!(saved.default_provider, "glm");
    assert_eq!(saved.providers["glm"].api_key, "glm-secret");
}
