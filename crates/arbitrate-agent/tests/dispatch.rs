mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::{Agent, Event};
use arbitrate_tools::{
    cancel::ExecContext,
    registry::{Tool, ToolFuture},
};
use std::sync::Arc;
use support::*;
use tools::*;

struct Gate(&'static str, bool, Arc<tokio::sync::Barrier>);
impl Tool for Gate {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        "gate"
    }
    fn schema_json(&self) -> &str {
        "{}"
    }
    fn is_read_only(&self) -> bool {
        self.1
    }
    fn execute<'a>(&'a self, _: &'a ExecContext, args: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            assert_eq!(args, "{}");
            self.2.wait().await;
            Ok(self.0.into())
        })
    }
}
#[tokio::test]
async fn overlap_reads_serialize_effects_commit_in_order() {
    let mut f = Fixture::new(&[]);
    let paths = arbitrate_core::paths::Paths::from_root(f.dir.0.join("home"));
    f.deps.memory.project = Some(Arc::new(
        arbitrate_state::memory::ProjectMemory::load_or_create(&paths, &f.dir.0, 10).unwrap(),
    ));
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    for (name, ro) in [("a", true), ("b", false), ("c", true)] {
        f.registry
            .register(Arc::new(Gate(name, ro, barrier.clone())))
            .unwrap();
    }
    let (_dir, tools) = f.build().await;
    assert!(
        !tools
            .tools
            .registry()
            .meta("memory_recall")
            .unwrap()
            .is_read_only
    );
    let s = Script::new(vec![
        vec![
            call("1", "a", ""),
            call("2", "b", "{}"),
            call("3", "c", "{}"),
            call("4", "memory_recall", r#"{"query":"x"}"#),
            call("5", "missing", "{}"),
            done("tool_calls"),
        ],
        answer("done"),
    ]);
    let mut cfg = s.config();
    cfg.tools = Some(tools);
    let a = Agent::new(cfg, vec![]);
    let e = run(&a, "start").await;
    let h = a.messages();
    assert_eq!(
        h.iter()
            .filter(|m| m.role == "tool")
            .map(|m| m.tool_call_id.as_str())
            .collect::<Vec<_>>(),
        ["1", "2", "3", "4", "5"]
    );
    assert_eq!(h[2].content, "a");
    assert_eq!(h[3].content, "b");
    assert!(!h[5].content.starts_with("tool error:"), "{:?}", h[5]);
    assert!(
        e.iter()
            .position(|e| matches!(e,Event::ToolExecEnd{call_id,..} if call_id=="4"))
            .unwrap()
            < e.iter()
                .position(|e| matches!(e,Event::ToolExecStart{call_id,..} if call_id=="5"))
                .unwrap()
    );
    assert!(
        h[6].content
            .starts_with("tool error: unknown tool: missing")
    );
    assert!(
        e.iter()
            .position(|e| matches!(e,Event::ToolExecEnd{call_id,..} if call_id=="2"))
            .unwrap()
            < e.iter()
                .position(|e| matches!(e,Event::ToolExecStart{call_id,..} if call_id=="4"))
                .unwrap()
    );
    assert!(matches!(
        e.last(),
        Some(Event::AgentEnd {
            tool_calls: 5,
            turns: 2,
            ..
        })
    ));
}

use arbitrate_agent::hooks::*;
use arbitrate_tools::{cancel::CancelSignal, permission::Workflow};
use std::sync::Mutex;
const WRITE: &str = r#"{"path":"blocked","content":"x"}"#;
const BASH: &str = r#"{"command":"echo x > blocked"}"#;
const GIT: &str = r#"{"subcommand":"diff","args":["--output=blocked"]}"#;
#[derive(Default)]
struct Audit(Mutex<Vec<PostToolUseEvent>>);
impl PreToolUseHook for Audit {
    fn on_pre_tool_use<'a>(
        &'a self,
        i: PreToolUseIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PreToolUseOut, HookError>> {
        Box::pin(async move {
            let args = match i.name {
                "bash" => BASH,
                "git" => GIT,
                "write" => WRITE,
                "read" => return Err(std::io::Error::other("stop here").into()),
                _ => panic!("unexpected pre-hook"),
            };
            Ok(PreToolUseOut {
                args: Some(args.into()),
                deny: String::new(),
            })
        })
    }
}
impl Observer<PostToolUseEvent> for Audit {
    fn observe<'a>(
        &'a self,
        e: &'a PostToolUseEvent,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.0.lock().unwrap().push(e.clone());
        })
    }
}
#[tokio::test]
async fn final_args_gate_and_audit() {
    let f = Fixture::new(&[]);
    f.bridge.policy.set_workflow(Workflow::PlanAnalyze);
    let (dir, tools) = f.build().await;
    let s = Script::new(vec![
        vec![
            call("1", "write", "{}"),
            call("2", "git", r#"{"subcommand":"status"}"#),
            call("3", "bash", r#"{"command":"pwd"}"#),
            call("4", "read", "{}"),
            call("5", "not_found", "{}"),
            done("tool_calls"),
        ],
        answer("ok"),
    ]);
    let mut cfg = s.config();
    let audit = Arc::new(Audit::default());
    cfg.hooks.register_pre_tool_use("rewrite", audit.clone());
    cfg.hooks.register_post_tool_use("observe", audit.clone());
    cfg.tools = Some(tools);
    let agent = Agent::new(cfg, vec![]);
    let events = run(&agent, "ask").await;
    assert!(!dir.0.join("blocked").exists());
    assert!(!events.iter().any(|e| matches!(e, Event::ToolDelta { .. })));
    let h = agent.messages();
    assert_eq!(h[1].tool_calls.len(), 5);
    for t in &h[1].tool_calls {
        assert!(events.iter().any(|e|matches!(e,Event::ToolExecEnd{args,call_id,..} if *call_id==t.id && *args==t.arguments)));
    }
    assert!(
        h[2..7]
            .iter()
            .all(|m| m.content.starts_with("tool error: ")),
        "{h:?}"
    );
    assert!(h[5].content.contains("stop here"));
    let recorded = audit.0.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    for args in [WRITE, BASH, GIT] {
        assert!(
            recorded.iter().any(|e| e.args == args && e.error.is_some()),
            "{recorded:?}"
        );
    }
}
