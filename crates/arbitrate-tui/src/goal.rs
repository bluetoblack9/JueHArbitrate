//! Goal transitions for the inline model and its session effects.

use std::time::Duration;

use arbitrate_agent::goal::{Caps, TurnResult, Verdict, continuation};

use crate::{
    model::{Deferred, Model},
    msg::{Effect, GoalToken},
    ports::Submission,
    render::Block,
};

struct ActiveGoal {
    condition: String,
    generation: u64,
    turns: usize,
    stalls: usize,
    started: Duration,
    max_turns: usize,
    stall_limit: usize,
}

struct GoalWrite {
    token: GoalToken,
    condition: String,
    announce: bool,
}

struct Judgment {
    token: GoalToken,
    work: TurnResult,
    verdict: Option<Result<Verdict, String>>,
}

enum HeaderChange {
    Start(String),
    Clear { drain: bool, announce: bool },
}

#[derive(Default)]
pub(crate) struct GoalState {
    persisted: String,
    active: Option<ActiveGoal>,
    writing: Option<GoalWrite>,
    changing: Option<HeaderChange>,
    judging: Option<Judgment>,
    submitting: Option<GoalToken>,
    deferred_switch: Option<&'static str>,
}

impl GoalState {
    pub(crate) fn new(persisted: String) -> Self {
        Self {
            persisted,
            ..Self::default()
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn writing(&self) -> bool {
        self.writing.is_some() || self.changing.is_some()
    }

    pub(crate) fn judging(&self) -> bool {
        self.judging.is_some()
    }

    pub(crate) fn switch_pending(&self) -> bool {
        self.deferred_switch.is_some()
    }

    pub(crate) fn shutdown_condition(&self) -> Option<&str> {
        match self.changing.as_ref()? {
            HeaderChange::Start(condition) => Some(condition),
            HeaderChange::Clear { .. } => Some(""),
        }
    }

    pub(crate) fn shutdown_write_error(&self, token: &GoalToken, err: &str) -> Block {
        let clearing = self
            .writing
            .as_ref()
            .is_some_and(|w| w.token == *token && w.condition.is_empty());
        goal_write_error(clearing, err)
    }
}

pub(crate) fn goal_write_error(clearing: bool, err: &str) -> Block {
    Block::Error(if clearing {
        format!("/goal clear: {err}. The saved goal may still be present.")
    } else {
        format!("/goal: {err}")
    })
}

fn notice(message: String) -> Effect {
    Effect::Commit(Block::Notice(message))
}

fn error(message: String) -> Effect {
    Effect::Commit(Block::Error(message))
}

impl Model {
    fn goal_token(&mut self, generation: u64) -> GoalToken {
        GoalToken {
            session_id: self.start.session_id.clone(),
            generation,
            turn_version: self.start.turn_version,
            request: self.next_id(),
        }
    }

    fn current_goal_token(&self, token: &GoalToken) -> bool {
        token.session_id == self.start.session_id
            && token.turn_version == self.start.turn_version
            && self
                .goal
                .active
                .as_ref()
                .is_some_and(|g| g.generation == token.generation)
    }

    fn activate_goal(&mut self, condition: String) {
        let caps = Caps::default().with_defaults();
        self.goal.active = Some(ActiveGoal {
            condition,
            generation: self.next_id(),
            turns: 0,
            stalls: 0,
            started: self.now,
            max_turns: caps.max_turns as usize,
            stall_limit: caps.stall_limit as usize,
        });
    }

    pub(crate) fn resume_goal(&mut self) -> Vec<Effect> {
        if !self.start.interactive
            || !self.start.goal_available
            || self.start.resume_goal.is_empty()
            || self.goal.persisted.is_empty()
            || self.goal.active()
        {
            return vec![];
        }
        let condition = std::mem::take(&mut self.start.resume_goal);
        self.activate_goal(condition.clone());
        vec![
            notice(format!(
                "🎯 resuming goal: {}   (Esc or /goal clear to stop)",
                crate::run::truncate_one_line(&condition, 60)
            )),
            Effect::GoalActive(true),
            self.goal_submission(condition),
        ]
    }

    pub(crate) fn goal_command(&mut self, condition: &str) -> Vec<Effect> {
        match condition {
            "" => {
                let status = self.goal.active.as_ref().map_or_else(
                    || "no active goal — usage: /goal <condition>".into(),
                    |goal| {
                        let elapsed = self.now.saturating_sub(goal.started);
                        let seconds = elapsed
                            .as_secs()
                            .saturating_add(u64::from(elapsed.subsec_millis() >= 500));
                        format!(
                            "🎯 goal: {} · turn {}/{} · {}s",
                            crate::run::truncate_one_line(&goal.condition, 50),
                            goal.turns,
                            goal.max_turns,
                            seconds,
                        )
                    },
                );
                vec![notice(status)]
            }
            "clear"
                if !self.goal.active()
                    && !self.goal.writing()
                    && self.goal.persisted.is_empty() =>
            {
                vec![notice("no active goal".into())]
            }
            "clear" => self.stop_and_clear_goal(false, true),
            _ if !self.start.goal_available => {
                vec![error(
                    "/goal needs a judge model (unavailable in this session)".into(),
                )]
            }
            _ if self.busy() => {
                vec![error(
                    "can't start a goal mid-turn — wait for it to finish or press Esc first".into(),
                )]
            }
            _ if self.ui.switch_id().is_some() => {
                vec![error("can't start a goal while switching sessions".into())]
            }
            _ if matches!(self.goal.changing, Some(HeaderChange::Clear { .. })) => {
                vec![error(
                    "wait for the previous goal to clear before starting another".into(),
                )]
            }
            _ => {
                let mut effects = self.stop_goal();
                self.goal.changing = Some(HeaderChange::Start(condition.into()));
                effects.extend(self.process_goal_change());
                effects
            }
        }
    }

    fn process_goal_change(&mut self) -> Vec<Effect> {
        if self.goal.writing.is_some() || self.ui.switch_id().is_some() {
            return vec![];
        }
        match self.goal.changing.take() {
            Some(HeaderChange::Start(condition)) => {
                self.activate_goal(condition.clone());
                let generation = self.goal.active.as_ref().unwrap().generation;
                vec![
                    notice(format!(
                        "▶ goal: {}   (Esc or /goal clear to stop)",
                        crate::run::truncate_one_line(&condition, 70)
                    )),
                    self.write_goal(generation, condition, false),
                ]
            }
            Some(clear @ HeaderChange::Clear { drain: true, .. }) if self.busy() => {
                self.goal.changing = Some(clear);
                vec![]
            }
            Some(HeaderChange::Clear { announce, .. }) => {
                let generation = self.next_id();
                vec![self.write_goal(generation, String::new(), announce)]
            }
            None => vec![],
        }
    }

    fn write_goal(&mut self, generation: u64, condition: String, announce: bool) -> Effect {
        let token = self.goal_token(generation);
        self.goal.writing = Some(GoalWrite {
            token: token.clone(),
            condition: condition.clone(),
            announce,
        });
        Effect::GoalWrite(token, condition)
    }

    pub(crate) fn goal_written(
        &mut self,
        token: GoalToken,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        if self.goal.writing.as_ref().is_none_or(|w| w.token != token)
            || token.session_id != self.start.session_id
        {
            return vec![];
        }
        let GoalWrite {
            condition,
            announce,
            ..
        } = self.goal.writing.take().unwrap();
        let mut effects = match result {
            Ok(()) => {
                self.goal.persisted.clone_from(&condition);
                if announce {
                    vec![notice("■ goal cleared".into())]
                } else {
                    vec![]
                }
            }
            Err(err) => {
                let mut effects =
                    vec![Effect::Commit(goal_write_error(condition.is_empty(), &err))];
                if self.current_goal_token(&token) {
                    effects.extend(self.stop_goal());
                }
                effects
            }
        };
        effects.extend(self.process_goal_change());
        if self.goal.writing() {
            return effects;
        }
        if self.current_goal_token(&token) && !condition.is_empty() {
            effects.push(Effect::GoalActive(true));
            effects.push(self.goal_submission(condition));
            return effects;
        }
        effects.extend(self.goal_pending_switch());
        effects.extend(self.resume_queue());
        effects
    }

    fn goal_submission(&mut self, directive: String) -> Effect {
        let token = self.goal_token(self.goal.active.as_ref().unwrap().generation);
        self.goal.submitting = Some(token.clone());
        Effect::GoalSubmit(token, directive)
    }

    pub(crate) fn submit_goal(&mut self, token: GoalToken, text: String) -> Vec<Effect> {
        if !self.current_goal_token(&token)
            || self.goal.submitting.as_ref() != Some(&token)
            || self.busy()
            || self.ui.switch_id().is_some()
        {
            return vec![];
        }
        self.goal.submitting = None;
        self.defer(Deferred::Send(Submission {
            text,
            ..Default::default()
        }))
    }

    pub(crate) fn stop_goal(&mut self) -> Vec<Effect> {
        self.goal.submitting = None;
        let mut effects = vec![];
        if self.goal.active.take().is_some() {
            effects.push(Effect::GoalActive(false));
        }
        if self.goal.judging.take().is_some() {
            effects.push(Effect::CancelGoalJudge);
        }
        effects
    }

    fn stop_and_clear_goal(&mut self, drain: bool, announce: bool) -> Vec<Effect> {
        let mut effects = self.stop_goal();
        if self
            .goal
            .writing
            .as_ref()
            .is_some_and(|w| w.condition.is_empty())
        {
            self.goal.changing = None;
        } else {
            self.goal.changing = Some(HeaderChange::Clear { drain, announce });
        }
        effects.extend(self.process_goal_change());
        effects
    }

    pub(crate) fn cancel_goal(&mut self) -> Vec<Effect> {
        if !self.goal.active() && !matches!(self.goal.changing, Some(HeaderChange::Start(_))) {
            return vec![];
        }
        self.goal.deferred_switch = None;
        if self.ui.switch_id().is_some() {
            // The host may already have published a new session. Acknowledge a
            // queued clear only after we know which writer is still active.
            return self.stop_and_clear_goal(true, true);
        }
        let mut effects = vec![notice("■ goal canceled".into())];
        effects.extend(self.stop_and_clear_goal(true, false));
        effects
    }

    pub(crate) fn manual_goal_turn(&mut self) -> Vec<Effect> {
        self.goal.submitting = None;
        if self.goal.judging.take().is_some() {
            vec![Effect::CancelGoalJudge]
        } else {
            vec![]
        }
    }

    pub(crate) fn goal_idle(&mut self, judge: bool) -> Vec<Effect> {
        let mut effects = self.process_goal_change();
        if judge && let Some(goal) = self.goal.active.as_mut() {
            goal.turns += 1;
            effects.push(notice(format!(
                "🎯 goal turn {} done — judging…",
                goal.turns
            )));
            effects.push(self.judge_goal(self.stream.goal_work.clone()));
        }
        effects.extend(self.goal_pending_switch());
        effects
    }

    fn judge_goal(&mut self, work: TurnResult) -> Effect {
        let goal = self.goal.active.as_ref().unwrap();
        let condition = goal.condition.clone();
        let token = self.goal_token(goal.generation);
        self.goal.judging = Some(Judgment {
            token: token.clone(),
            work: work.clone(),
            verdict: None,
        });
        Effect::GoalJudge(token, condition, work)
    }

    pub(crate) fn goal_judged(
        &mut self,
        token: GoalToken,
        verdict: Result<Verdict, String>,
    ) -> Vec<Effect> {
        if !self.current_goal_token(&token) || self.busy() {
            return vec![];
        }
        let Some(judgment) = self.goal.judging.as_mut().filter(|j| j.token == token) else {
            return vec![];
        };
        if self.ui.switch_id().is_some() {
            judgment.verdict = Some(verdict);
            return vec![];
        }
        let work = self.goal.judging.take().unwrap().work;
        let verdict = verdict.unwrap_or_else(|why| Verdict {
            met: false,
            reason: format!("judge error: {why}"),
            hint: String::new(),
        });
        let goal = self.goal.active.as_mut().unwrap();
        goal.stalls = if work.tool_calls == 0 {
            goal.stalls + 1
        } else {
            0
        };
        let message = if verdict.met {
            format!(
                "✓ goal met after {} turn(s): {}",
                goal.turns, verdict.reason
            )
        } else if goal.turns >= goal.max_turns {
            format!(
                "■ goal stopped: hit max turns ({}). last: {}",
                goal.max_turns, verdict.reason
            )
        } else if goal.stalls >= goal.stall_limit {
            format!(
                "■ goal stopped: no progress for {} turns. last: {}",
                goal.stalls, verdict.reason
            )
        } else {
            let directive = continuation(&goal.condition, &verdict);
            return vec![self.goal_submission(directive)];
        };
        let mut effects = vec![notice(message)];
        effects.extend(self.stop_and_clear_goal(false, false));
        effects
    }

    pub(crate) fn defer_goal_switch(&mut self, command: &'static str) -> bool {
        if !self.goal.writing() {
            return false;
        }
        self.goal.deferred_switch = Some(command);
        true
    }

    fn goal_pending_switch(&mut self) -> Vec<Effect> {
        // A successful switch rebuilds the model. Drain manual submissions
        // accepted by this session before allowing that handoff.
        if self.busy() || self.goal.writing() || self.queue.is_some() || self.steer.is_some() {
            return vec![];
        }
        self.goal
            .deferred_switch
            .take()
            .map_or_else(Vec::new, |command| self.command(command.into()))
    }

    pub(crate) fn goal_switch_failed(&mut self) -> Vec<Effect> {
        let mut effects = self.process_goal_change();
        if let Some(judge) = self.goal.judging.as_mut()
            && let Some(verdict) = judge.verdict.take()
        {
            let token = judge.token.clone();
            effects.extend(self.goal_judged(token, verdict));
        }
        effects
    }

    pub(crate) fn transfer_goal(&mut self, next: &mut Self, compact: bool) -> Vec<Effect> {
        if !compact {
            let mut effects = self.stop_goal();
            if matches!(self.goal.changing, Some(HeaderChange::Clear { .. })) {
                effects.push(notice(format!(
                    "Session switched before cancellation. Resume {} and use /goal clear to remove the saved goal.",
                    self.start.session_id
                )));
            }
            return effects;
        }
        let mut effects = Vec::new();
        next.goal.active = self.goal.active.take();
        next.goal.changing = self.goal.changing.take();
        if let Some(goal) = next.goal.active.as_mut() {
            next.seq += 1;
            goal.generation = next.seq;
        }
        if let Some(judge) = self.goal.judging.take() {
            effects.push(Effect::CancelGoalJudge);
            if next.goal.active() {
                effects.push(next.judge_goal(judge.work));
            }
        }
        effects.extend(next.process_goal_change());
        effects
    }

    pub(crate) fn update_goal_badge(&mut self) {
        self.start.status.set_goal_turns(
            self.goal
                .active
                .as_ref()
                .map(|goal| (goal.turns, goal.max_turns)),
        );
    }
}
