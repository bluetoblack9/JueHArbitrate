//! Bridge synchronous plan callbacks to a single session's policy and ordered events.
use crate::Event;
use arbitrate_tools::{
    permission::{Policy, Workflow},
    tools::{
        plan::{self, Action, RecoveryDecision, Status},
        propose,
    },
};
use std::sync::{Arc, Mutex, Weak};

pub struct PlanBridge {
    pub plan: Arc<plan::Plan>,
    pub policy: Arc<Policy>,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    batch: bool,
    // Only the serial plan/propose call may publish here. Drain before ToolExecEnd.
    events: Option<Vec<Event>>,
}
struct Steps(Weak<PlanBridge>);
impl plan::Sink for Steps {
    fn step_changed(
        &self,
        action: Option<(Action, usize)>,
        steps: Vec<plan::Step>,
        active: Option<usize>,
    ) {
        let Some(b) = self.0.upgrade() else { return };
        let mut state = b.state.lock().unwrap();
        if active.is_none() || action.is_none() {
            b.policy.set_pre_approved(false);
        } else if matches!(action, Some((Action::Start, _))) {
            b.policy
                .set_pre_approved(state.batch && b.policy.workflow() == Workflow::PlanExecute);
        }
        if let Some(events) = &mut state.events {
            events.push(Event::PlanStepUpdated {
                steps,
                current_idx: active.map_or(-1, |i| i as isize),
            });
        }
    }
}
impl PlanBridge {
    pub fn new(policy: Arc<Policy>) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            plan: Arc::new(plan::Plan::new(Some(Arc::new(Steps(weak.clone()))))),
            policy,
            state: Mutex::default(),
        })
    }
    pub fn restore(&self, recovered: plan::RecoveredPlan) {
        let workflow = match recovered.decision {
            RecoveryDecision::Execute => Workflow::PlanExecute,
            RecoveryDecision::Analyze => Workflow::PlanAnalyze,
            RecoveryDecision::Exit => Workflow::None,
            RecoveryDecision::Unrecorded => self.policy.workflow(),
        };
        self.transition(workflow, false);
        self.plan.restore(recovered.steps, recovered.active);
    }
    pub fn interrupt(&self) {
        self.policy.set_pre_approved(false);
    }
    /// Revoke per-step batch pre-approval when switching sessions (e.g. `/branch`)
    /// without erasing the active plan steps.
    pub fn revoke_batch(&self) {
        self.state.lock().unwrap().batch = false;
        self.policy.set_pre_approved(false);
    }
    /// Reset session-scoped plan steps, batch mode, pending events, and temporary
    /// pre-approvals while preserving the user's permission preference and workflow.
    pub fn reset(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.batch = false;
            state.events = None;
        }
        // Release the bridge lock before calling `plan.clear()` so `Steps::step_changed`
        // cannot deadlock and emits no stale events.
        self.plan.clear();
        self.policy.set_pre_approved(false);
    }
    pub(crate) fn begin(&self) {
        self.state.lock().unwrap().events = Some(Vec::with_capacity(2));
    }
    pub(crate) fn drain(&self) -> Vec<Event> {
        self.state.lock().unwrap().events.take().unwrap_or_default()
    }
    fn transition(&self, workflow: Workflow, batch: bool) {
        self.state.lock().unwrap().batch = batch;
        self.policy.set_workflow(workflow);
    }
    fn push(&self, e: Event) {
        if let Some(events) = &mut self.state.lock().unwrap().events {
            events.push(e);
        }
    }
}
impl propose::Sink for PlanBridge {
    fn approved(&self, steps: &[String], batch: bool) {
        self.transition(Workflow::PlanExecute, batch);
        self.plan.seed(steps);
        self.push(Event::PlanProposalApproved {
            steps: steps.to_vec(),
        });
    }
    fn adjust_requested(&self, feedback: &str) {
        self.transition(Workflow::PlanAnalyze, false);
        self.push(Event::PlanProposalAdjustRequested {
            feedback: feedback.into(),
        });
    }
    fn cancelled(&self) {
        self.transition(Workflow::None, false);
        self.plan.clear();
        self.push(Event::PlanProposalCancelled);
    }
}
impl propose::ProgressReporter for PlanBridge {
    fn progress_summary(&self) -> String {
        let (steps, _) = self.plan.snapshot();
        let mut groups = Vec::new();
        for (status, label) in [
            (Status::Completed, "completed"),
            (Status::InProgress, "in_progress"),
            (Status::Skipped, "skipped"),
            (Status::Pending, "pending"),
        ] {
            let ids: Vec<_> = steps
                .iter()
                .enumerate()
                .filter(|(_, s)| s.status == status)
                .map(|(i, _)| (i + 1).to_string())
                .collect();
            if !ids.is_empty() {
                groups.push(format!("{label}: {}", ids.join(",")));
            }
        }
        if groups.is_empty() {
            String::new()
        } else {
            format!("{}.", groups.join("; "))
        }
    }
}
impl propose::DuplicateChecker for PlanBridge {
    fn active_approved_steps(&self) -> Option<Vec<String>> {
        (self.policy.workflow() == Workflow::PlanExecute)
            .then(|| self.plan.snapshot().0.into_iter().map(|s| s.text).collect())
    }
}
