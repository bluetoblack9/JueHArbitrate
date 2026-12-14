#[path = "../crates/arbitrate-agent/tests/support/mod.rs"]
mod script;
mod support;
use arbitrate_agent::{
    hooks::{HookFuture, NativeProcessExecutor, ProcessCommand, ProcessExecutor, ProcessOutput},
    hooksconfig::TrustPreview,
    session::{SessionBuilder, Storage},
};
use arbitrate_core::paths::{Paths, project_hooks_toml, project_mcp_json};
use arbitrate_state::session::{Session, Store};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    permission::Preference,
};
use script::{Script, answer, call, done, run};
use serde_json::json;
use std::{fs, sync::Arc};

struct Inject;
impl ProcessExecutor for Inject {
    fn run<'a>(
        &'a self,
        mut request: ProcessCommand,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ProcessOutput> {
        // Route syntax and execution through a Rust child on every platform.
        assert_eq!(request.args.last().unwrap(), "inject");
        request.program = std::env::current_exe().unwrap();
        request.env.push((
            "ARBITRATE_HOOK_FIXTURE".into(),
            if request.args[0] == "-n" {
                "check"
            } else {
                "run"
            }
            .into(),
        ));
        request.args = vec!["--exact".into(), "hook_child".into(), "--nocapture".into()];
        NativeProcessExecutor.run(request, cancel)
    }
}

#[test]
fn hook_child() {
    if std::env::var("ARBITRATE_HOOK_FIXTURE").as_deref() == Ok("run") {
        assert_eq!(std::env::var("SEEK_EVENT").unwrap(), "pre_prompt_inject");
        assert!(!std::env::var("SEEK_SESSION_ID").unwrap().is_empty());
        println!("trusted fixture");
    }
}
#[tokio::test]
async fn trust_and_prefix_survive_reassembly() {
    let root = support::TempRoot::new("agent-session-mcp");
    let paths = Paths::from_root(root.user_root());
    let cwd = root.project_canonical("project");
    let file = cwd.join("fixture script.json");
    fs::write(&file,json!([
        {"match_method":"initialize","respond":{"jsonrpc":"2.0","result":{
            "protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"stdio fixture","version":"1"}
        }}},
        {"match_method":"tools/list","respond":{"jsonrpc":"2.0","result":{"tools":[{"name":"raw","description":"Fixture tool.","inputSchema":{"type":"object"}}]}}},
        {"match_method":"tools/call","match_tool":"raw","respond":{"jsonrpc":"2.0","result":{"content":[{"type":"text","text":"mcp result"}]}}}
    ]).to_string()).unwrap();
    let config = project_mcp_json(&cwd);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        config,
        json!({"mcpServers":{"fixture":{"command":env!("CARGO_BIN_EXE_mcp-mock"),"args":[file]}}})
            .to_string(),
    )
    .unwrap();
    fs::write(
        project_hooks_toml(&cwd),
        "[[pre_prompt_inject]]\nname='ctx'\ncommand='inject'\n",
    )
    .unwrap();
    let (_source, c) = CancelSource::new();
    let mut first = None;
    for save in [true, false] {
        let before = support::snapshot_tree(&root.path);
        let mut approvals = vec![];
        let mut approve = |p: TrustPreview<'_>| {
            approvals.push(p.hooks.is_some());
            true
        };
        let script = Script::new(vec![
            vec![call("m", "fixture__raw", "{}"), done("tool_calls")],
            answer("ok"),
        ]);
        let mut b =
            SessionBuilder::new(&paths, &cwd, script.config(), Preference::Yolo, "date").unwrap();
        b.approve = Some(&mut approve);
        b.executor = Arc::new(Inject);
        b.options.whitelist = "fixture__raw,read";
        let storage = if save {
            Storage::Save(
                Store::at(paths.sessions())
                    .unwrap()
                    .create(Session::new("model", "", "", false, true).unwrap())
                    .unwrap(),
            )
        } else {
            Storage::Memory(None)
        };
        let rt = b.start(storage, &c).await.unwrap();
        assert!(rt.diagnostics.is_empty(), "{:?}", rt.diagnostics);
        assert_eq!(rt.tools.registry().names(), ["fixture__raw", "read"]);
        assert!(rt.tools.mcp_section().contains("fixture__raw"));
        let events = run(&rt.agent, "question").await;
        let prefix = {
            let requests = script.requests.lock().unwrap();
            assert_eq!(requests.len(), 2, "{events:?}");
            assert_eq!(
                requests[1].messages.last().unwrap().content,
                "mcp result",
                "{events:?}"
            );
            assert!(
                requests[0]
                    .messages
                    .iter()
                    .any(|m| m.content.contains("trusted fixture"))
            );
            let system = requests[0].messages[0].content.clone();
            assert!(system.contains("fixture__raw"));
            (
                system,
                serde_json::to_vec(rt.tools.registry().wire()).unwrap(),
            )
        };
        assert!(rt.shutdown().await.is_empty());
        if save {
            assert_eq!(approvals, [true, false]);
            first = Some(prefix);
        } else {
            assert!(approvals.is_empty());
            assert_eq!(Some(prefix), first);
            assert_eq!(support::snapshot_tree(&root.path), before);
        }
    }
    let script = Script::new(vec![]);
    let mut bad =
        SessionBuilder::new(&paths, &cwd, script.config(), Preference::Ask, "date").unwrap();
    bad.executor = Arc::new(Inject);
    bad.options.whitelist = "fixture__missing";
    assert!(
        bad.start(Storage::Memory(None), &c)
            .await
            .err()
            .unwrap()
            .contains("fixture__missing")
    );
}
