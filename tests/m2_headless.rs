mod support;
use std::process::{Command, Output};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
};

fn run(root: &TempRoot, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .env_clear()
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
