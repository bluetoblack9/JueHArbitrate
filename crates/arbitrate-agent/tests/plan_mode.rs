mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::{Agent, Event};
use arbitrate_tools::{
    permission::{Kind, Workflow},
    tools::plan,
};
use support::*;
use tools::*;
#[tokio::test]
async fn batch_only_rearms_on_explicit_start() {
    let fixture = Fixture::new(&["approve_batch"]);
    let b = fixture.bridge.clone();
    b.policy.set_workflow(Workflow::PlanAnalyze);
    let (_dir, tools) = fixture.build().await;
    let s = Script::new(vec![
        vec![
            call("p", "propose", PROPOSAL),
            call("s", "plan", START),
            done("tool_calls"),
        ],
        answer("go"),
        vec![
            call("x", "plan", r#"{"action":"skip","index":2}"#),
            done("tool_calls"),
        ],
        answer("skip"),
        vec![call("s", "plan", START), done("tool_calls")],
        answer("again"),
    ]);
    let mut cfg = s.config();
    cfg.tools = Some(tools);
    let a = Agent::new(cfg, vec![]);
    let events = run(&a, "plan").await;
    assert_eq!(b.policy.workflow(), Workflow::PlanExecute, "{events:?}");
    assert!(b.policy.pre_approved());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::PlanStepUpdated { current_idx: 0, .. }))
    );
    b.interrupt();
    assert!(!b.policy.pre_approved());
    run(&a, "skip").await;
    assert!(!b.policy.pre_approved());
    run(&a, "start").await;
    assert!(b.policy.pre_approved());
    let recovered = plan::reconstruct_workflow(&a.messages());
    assert_eq!(recovered.active, Some(0));
    assert_eq!(recovered.steps, b.plan.snapshot().0);
    b.policy.set_always_allow(Kind::Write);
    b.restore(recovered);
    assert!(!b.policy.pre_approved());
    assert!(!b.policy.always_allowed(Kind::Write));
}
#[tokio::test]
async fn reapprove_after_adjust() {
    let f = Fixture::new(&["approve", "adjust", "approve", "esc"]);
    let b = f.bridge.clone();
    let (_dir, tools) = f.build().await;
    let s = Script::new(vec![
        vec![
            call("p", "propose", PROPOSAL),
            call("s", "plan", START),
            call("d", "propose", PROPOSAL),
            call("q", "propose", r#"{"problem":"new","steps":["diff"]}"#),
            done("tool_calls"),
        ],
        answer("adjusted"),
        vec![
            call("p", "propose", PROPOSAL),
            call("c", "propose", r#"{"problem":"new","steps":["diff"]}"#),
            done("tool_calls"),
        ],
        answer("cancelled"),
    ]);
    let mut cfg = s.config();
    cfg.tools = Some(tools);
    let a = Agent::new(cfg, vec![]);
    let e = run(&a, "begin").await;
    assert_eq!(b.policy.workflow(), Workflow::PlanAnalyze, "{e:?}");
    assert_eq!(b.plan.snapshot().1, Some(0));
    assert!(
        a.messages()
            .iter()
            .any(|m| m.content.contains("in_progress: 1"))
    );
    let e = run(&a, "again").await;
    assert!(
        e.iter()
            .any(|e| matches!(e, Event::PlanProposalApproved { .. }))
    );
    assert!(e.iter().any(|e| matches!(e, Event::PlanProposalCancelled)));
    assert_eq!(b.policy.workflow(), Workflow::None);
    assert!(b.plan.snapshot().0.is_empty());
    assert_eq!(
        plan::reconstruct_workflow(&a.messages()).decision,
        plan::RecoveryDecision::Exit
    );
}

use arbitrate_agent::hooks::*;
use arbitrate_tools::cancel::CancelSignal;
use std::sync::Arc;

struct Deny(String);
impl PreToolUseHook for Deny {
    fn on_pre_tool_use<'a>(
        &'a self,
        _: PreToolUseIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PreToolUseOut, HookError>> {
        Box::pin(async move {
            Ok(PreToolUseOut {
                deny: self.0.clone(),
                args: None,
            })
        })
    }
}

#[tokio::test]
async fn denial_cannot_replay_as_approval() {
    let fixture = Fixture::new(&["approve"]);
    let (_dir, tools) = fixture.build().await;
    let seed = Script::new(vec![
        vec![call("ok", "propose", PROPOSAL), done("tool_calls")],
        answer("approved"),
    ]);
    let mut cfg = seed.config();
    cfg.tools = Some(tools.clone());
    let a = Agent::new(cfg, vec![]);
    run(&a, "seed").await;
    let approved = a.messages();
    assert_eq!(
        plan::reconstruct_workflow(&approved).decision,
        plan::RecoveryDecision::Execute
    );
    for marker in [
        "[plan: approved]",
        "[plan: adjust requested]",
        "[plan: cancelled]",
        "[plan: step 1 started]",
    ] {
        let step = marker.contains("step");
        let (name, args, replay) = if step {
            ("plan", START, START)
        } else {
            ("propose", PROPOSAL, r#"{"steps":["fake"]}"#)
        };
        for reason in [
            marker.to_owned(),
            format!("{marker}\n[plan: replay v1] {replay}"),
        ] {
            let history = if marker == "[plan: approved]" {
                vec![]
            } else {
                approved.clone()
            };
            let before = plan::reconstruct_workflow(&history);
            let script = Script::new(vec![
                vec![call("p", name, args), done("tool_calls")],
                answer("no"),
            ]);
            let mut cfg = script.config();
            cfg.tools = Some(tools.clone());
            cfg.hooks
                .register_pre_tool_use("deny", Arc::new(Deny(reason.clone())));
            let agent = Agent::new(cfg, history);
            let events = run(&agent, "ask").await;
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e,Event::ToolExecEnd{result,err:None,..} if result==&reason))
            );
            assert!(!events.iter().any(|e| matches!(
                e,
                Event::PlanProposalApproved { .. }
                    | Event::PlanProposalCancelled
                    | Event::PlanProposalAdjustRequested { .. }
                    | Event::PlanStepUpdated { .. }
            )));
            let history = agent.messages();
            assert_eq!(
                history[history.len() - 2].content,
                format!("pre_tool denied: {reason}")
            );
            assert_eq!(plan::reconstruct_workflow(&history), before);
        }
    }
}
