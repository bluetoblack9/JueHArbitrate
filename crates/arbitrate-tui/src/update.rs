//! Synchronous state transitions. Only the driver owns terminal and session handles.
use crate::{
    elm::{AppModel, CoreMsg},
    model::{Deferred, Mode, Model, Phase, PredictionState},
    msg::{Effect, Intent, Msg, StreamingTurn, Target},
    ports::Submission,
    render::Block,
};
use arbitrate_agent::{Event, Notification};
use std::time::Duration;

impl Model {
    pub(crate) fn invalidate(&mut self) -> Vec<Effect> {
        self.edit += 1;
        self.suggestion = None;
        if self.prediction.as_ref().is_some_and(|p| p.value.is_none()) {
            self.prediction = None;
            return vec![Effect::CancelPrediction];
        }
        vec![]
    }
    fn can_suggest(&self) -> bool {
        !self.goal.active()
            && !self.goal.writing()
            && !self.goal.switch_pending()
            && !self.busy()
            && self.deferred.is_none()
            && self.editor.text().is_empty()
            && self.target() == Target::Chat
            && !self.paths.open
            && !self.commands.open
            && self.capture.is_none()
    }
    pub(crate) fn defer(&mut self, action: Deferred) -> Vec<Effect> {
        let mut fx = self.invalidate();
        fx.extend(self.stop_capture());
        if self.prediction.is_some() {
            self.deferred = Some(action);
            fx.push(Effect::CancelPrediction);
            return fx;
        }
        match action {
            Deferred::Command(text) if self.start.interactive => fx.extend(self.command(text)),
            Deferred::Command(text) => fx.push(Effect::Intent(Intent::Command(text))),
            Deferred::Quit => {
                self.ui.clear_secret();
                fx.extend(self.manual_goal_turn());
                // A switch may commit just before it sees cancellation. Use the
                // acknowledged session for the exit summary and resume command.
                if let Some(id) = self.ui.switch_id() {
                    self.deferred = Some(Deferred::Quit);
                    fx.push(Effect::CancelCommand(id));
                } else {
                    fx.push(Effect::Quit)
                }
            }
            Deferred::Switch(s) => {
                if matches!(self.phase, Phase::Streaming(_)) {
                    self.deferred = Some(Deferred::Switch(s));
                    fx.push(Effect::Cancel);
                    return fx;
                }
                if self.busy() {
                    fx.push(Effect::Cancel)
                }
                fx.extend(self.stop_goal());
                let mut new = Self::new(*s);
                if self.start.interactive {
                    fx.extend(self.ui.transfer_globals(&mut new.ui))
                }
                new.session_notify_after = self.session_notify_after;
                new.seq = self.seq;
                new.now = self.now;
                new.width = self.width;
                new.height = self.height;
                *self = new;
                fx.extend(self.scan());
            }
            Deferred::ProductSwitch {
                mut start,
                command,
                warnings,
            } => {
                if matches!(self.phase, Phase::Streaming(_)) {
                    self.deferred = Some(Deferred::ProductSwitch {
                        start,
                        command,
                        warnings,
                    });
                    fx.push(Effect::Cancel);
                    return fx;
                }
                if self.busy() {
                    fx.push(Effect::Cancel)
                }
                start.theme = self.start.theme;
                start.legacy = self.start.legacy;
                start.log_keys = self.start.log_keys;
                start.status.upgrade.clone_from(&self.start.status.upgrade);
                start.status.unix_seconds = self.start.status.unix_seconds;
                start.keys = Some(self.keys.clone());
                let mut recall = std::mem::take(&mut self.editor);
                let reasoning = self.show_reasoning;
                let mut new = Self::new(*start);
                if self.start.interactive {
                    fx.extend(self.ui.transfer_globals(&mut new.ui))
                }
                new.session_notify_after = self.session_notify_after;
                new.seq = self.seq;
                new.now = self.now;
                new.width = self.width;
                new.height = self.height;
                new.show_reasoning = reasoning;
                fx.extend(self.transfer_goal(&mut new, command == "/compact"));
                if command == "/clear" {
                    fx.push(Effect::Clear);
                } else {
                    recall.set(String::new());
                    new.editor = recall;
                }
                *self = new;
                fx.extend(self.scan());
                fx.extend(
                    warnings
                        .into_iter()
                        .map(|s| Effect::Commit(Block::Notice(s))),
                );
            }
            Deferred::Send(s) => {
                fx.extend(self.ui.after_prepare.drain(..).map(Effect::Set));
                fx.extend(self.ui.expire_queries());
                let id = self.next_id();
                self.phase = Phase::Preparing(id, s.clone());
                self.interrupted = false;
                self.finished = false;
                self.suggestible = false;
                fx.push(Effect::Prepare(id, s));
            }
        }
        fx
    }
    fn idle(
        &mut self,
        turn: StreamingTurn,
        version: u64,
        sync: Option<crate::ports::IdleSync>,
    ) -> Vec<Effect> {
        if !matches!(self.phase, Phase::Streaming(id) if id == turn.submission)
            || self.start.session_id != turn.session_id
        {
            return vec![];
        }
        let notification = self.session_notification();
        self.phase = Phase::Idle;
        self.start.turn_version = version;
        let view = self.view();
        let mut fx: Vec<_> = self
            .stream
            .close(self.now, view)
            .into_iter()
            .map(Effect::Commit)
            .collect();
        if let Some(notice) = notification {
            fx.push(Effect::NotifySession(turn.session_id, notice));
        }
        let mut sync_failed = false;
        if let Some(sync) = sync {
            self.start.status.model = sync.model;
            self.start.status.effort = sync.effort;
            if let Some(err) = sync.error {
                sync_failed = true;
                fx.push(Effect::Commit(Block::Error(err)));
            }
        }
        if sync_failed || self.stream.failed {
            fx.extend(self.stop_goal());
        }
        if let Some(action) = self.deferred.take() {
            fx.extend(self.defer(action));
            if !fx.iter().any(|effect| matches!(effect, Effect::Quit)) {
                fx.extend(self.goal_idle(false));
            }
            return fx;
        }
        let mut judge = false;
        if sync_failed {
            if let Some(pending) = self.steer.take().or_else(|| self.queue.take()) {
                self.queue = None;
                if self.editor.text().is_empty() && self.target() == Target::Chat {
                    fx.extend(self.stop_capture());
                    self.restore(pending);
                }
            }
        } else if self.interrupted {
            fx.push(Effect::Commit(Block::Notice("↰ interrupted".into())));
            if self.editor.text().is_empty()
                && self.target() == Target::Chat
                && let Some(last) = self.last.clone()
            {
                fx.extend(self.stop_capture());
                self.restore(last);
            }
        } else if self.queue.is_some() || self.steer.is_some() {
            fx.extend(self.resume_queue());
        } else if self.goal.active() {
            judge = self.finished && !self.stream.failed;
        } else if self.finished
            && self.suggestible
            && !self.stream.failed
            && self.start.suggestions
            && self.can_suggest()
        {
            let id = self.next_id();
            self.prediction = Some(PredictionState {
                id,
                edit: self.edit,
                token: crate::ports::PredictionToken {
                    session_id: self.start.session_id.clone(),
                    turn_version: version,
                },
                value: None,
            });
            fx.push(Effect::Predict(id));
        }

        self.interrupted = false;
        fx.extend(self.goal_idle(judge));
        fx
    }
    fn session_notification(&self) -> Option<Notification> {
        let threshold = self.session_notify_after?;
        let started = self.stream.started?;
        let elapsed = self.now.saturating_sub(started);
        if self.interrupted || elapsed < threshold {
            return None;
        }

        let rounded = elapsed.saturating_add(Duration::from_millis(500)).as_secs();
        let hours = rounded / 3600;
        let minutes = rounded / 60 % 60;
        let seconds = rounded % 60;
        let elapsed = if hours > 0 {
            format!("{hours}h{minutes}m{seconds}s")
        } else {
            crate::summary::duration(Duration::from_secs(rounded))
        };

        let body = match &self.last {
            Some(submission) => {
                let first = submission
                    .text
                    .split('\n')
                    .next()
                    .unwrap_or_default()
                    .trim();
                let mut chars = first.char_indices();
                match chars.nth(159) {
                    Some((end, _)) if chars.next().is_some() => format!("Task: {}…", &first[..end]),
                    _ => format!("Task: {first}"),
                }
            }
            None => "Your arbitrate task finished.".into(),
        };
        Some(Notification {
            event: "session.completed".into(),
            title: format!("arbitrate: task finished in {elapsed}"),
            body,
        })
    }

    fn failure(&mut self, s: Submission, why: String) -> Vec<Effect> {
        self.phase = Phase::Idle;
        let mut fx = vec![Effect::Commit(Block::Error(why))];
        fx.extend(self.stop_goal());
        fx.extend(self.ui.after_prepare.drain(..).map(Effect::Set));
        if self.editor.text().is_empty() && self.target() == Target::Chat {
            fx.extend(self.stop_capture());
            self.restore(s);
        }
        fx.extend(self.goal_idle(false));
        fx.extend(self.resume_queue());
        fx
    }
    pub(crate) fn resume_queue(&mut self) -> Vec<Effect> {
        if self.busy()
            || self.target() != Target::Chat
            || self.deferred.is_some()
            || self.goal.writing()
            || self.ui.switch_id().is_some()
        {
            return vec![];
        }
        let steering = self.steer.is_some();
        let Some(s) = self.steer.take().or_else(|| self.queue.take()) else {
            return vec![];
        };
        self.queue = None;
        let notice = if steering {
            "↪ steered".to_owned()
        } else {
            format!("↪ {}", crate::key_handler::preview(&s.text))
        };
        let mut fx = vec![Effect::Commit(Block::Notice(notice))];
        fx.extend(self.defer(Deferred::Send(s)));
        fx
    }
    fn agent_event(&mut self, event: Event) -> Vec<Effect> {
        if !matches!(self.phase, Phase::Streaming(_)) {
            return vec![];
        }
        match &event {
            Event::MessageEnd { message } if message.role == "assistant" => {
                self.suggestible =
                    message.tool_calls.is_empty() && !message.content.trim().is_empty()
            }
            Event::ToolExecStart { .. } => self.suggestible = false,
            Event::AgentEnd { .. } => self.finished = true,
            _ => {}
        }
        let view = self.view();
        self.stream
            .event(
                event,
                self.now,
                view,
                &mut self.start.status.mode,
                self.start.usage,
            )
            .into_iter()
            .map(Effect::Commit)
            .collect()
    }
    fn panel(
        &mut self,
        target: Target,
        lines: Option<Vec<ratatui::text::Line<'static>>>,
    ) -> Vec<Effect> {
        let old = self.target();
        if let Some(lines) = lines {
            self.panels.insert(target, lines);
        } else {
            self.panels.remove(&target);
        }
        let mut fx = self.invalidate();
        if old != self.target() || old == target {
            fx.extend(self.stop_capture())
        }
        fx
    }
    fn transition(&mut self, msg: Msg) -> Vec<Effect> {
        use CoreMsg as C;
        if matches!(self.deferred, Some(Deferred::Quit)) {
            match msg {
                Msg::CommandDone(id, result) if self.ui.switch_id() == Some(id) => {
                    self.deferred = None;
                    let mut fx = self.completed(id, result);
                    fx.push(Effect::Quit);
                    return fx;
                }
                Msg::Recorded(..) | Msg::Failed(_) => {}
                _ => return vec![],
            }
        }
        match msg {
            Msg::UpgradeHint(tag) => self.start.status.upgrade = tag,
            Msg::CommandDone(id, result) => return self.completed(id, result),
            Msg::Observed(result) => return vec![Effect::Commit(crate::observe::notice(result))],
            Msg::SettingChanged(setting, result) => return self.setting_changed(setting, result),
            Msg::Start => {
                let mut effects = self.scan();
                effects.extend(self.resume_goal());
                return effects;
            }
            Msg::Time(now, utc) => {
                self.now = now;
                self.start.status.unix_seconds = utc;
            }
            Msg::Keys(k) => self.keys = k,
            Msg::Usage(u) => self.start.usage = u,
            Msg::PlanPanel(lines) => self.plan_panel = lines,
            Msg::Panel(target, lines) => return self.panel(target, lines),
            Msg::Switch(start) => return self.defer(Deferred::Switch(start)),
            Msg::Failed(err) => {
                self.ui.clear_secret();
                return vec![Effect::Commit(Block::Error(err)), Effect::Quit];
            }
            Msg::Scanned(id, paths) if self.scan == id => {
                self.paths.install(paths, self.editor.text())
            }
            Msg::Captured(id, result) => return self.captured(id, result),
            Msg::ModeChanged(mode, result) => match result {
                Ok(()) => {
                    self.start.status.mode = mode;
                    self.stream.batch_approval = None;
                    self.stream.plan_steps.clear();
                    self.plan_panel.clear();
                    if mode != Mode::Execute {
                        self.stream.plan_current = -1;
                    }
                    return vec![Effect::Commit(Block::Notice(format!(
                        "mode: {}",
                        match mode {
                            Mode::Ask => "ask",
                            Mode::Analyze => "plan",
                            Mode::Yolo => "yolo",
                            Mode::Execute => "execute",
                        }
                    )))];
                }
                Err(e) => return vec![Effect::Commit(Block::Error(e))],
            },
            Msg::Prepared(id, r) if matches!(self.phase,Phase::Preparing(n,_) if n==id) => {
                let Phase::Preparing(_, s) = std::mem::replace(&mut self.phase, Phase::Idle) else {
                    unreachable!()
                };
                match r {
                    Err(e) => return self.failure(s, e),
                    Ok(prepared) => {
                        self.phase = Phase::Starting(id, s);
                        return vec![Effect::Dispatch(id, prepared)];
                    }
                }
            }
            Msg::Started(id, r) if matches!(self.phase,Phase::Starting(n,_) if n==id) => {
                let Phase::Starting(_, s) = std::mem::replace(&mut self.phase, Phase::Idle) else {
                    unreachable!()
                };
                match r {
                    Err(e) => return self.failure(s, e),
                    Ok(text) => {
                        self.phase = Phase::Streaming(id);
                        self.editor
                            .remember_with_images(s.text.clone(), s.images.clone());
                        self.last = Some(s);
                        self.stream.start(self.now);
                        return vec![Effect::Commit(Block::User(text))];
                    }
                }
            }
            Msg::Predicted(id, result)
                if self
                    .prediction
                    .as_ref()
                    .is_some_and(|p| p.id == id && p.value.is_none()) =>
            {
                let mut p = self.prediction.take().unwrap();
                if self.can_suggest()
                    && p.edit == self.edit
                    && let Some((token, text)) = result
                    && token == p.token
                    && token.session_id == self.start.session_id
                    && token.turn_version == self.start.turn_version
                    && !text.trim().is_empty()
                {
                    p.value = Some(text.clone());
                    self.prediction = Some(p);
                    return vec![Effect::Record(id, token, text)];
                }
            }
            Msg::Recorded(id, accepted)
                if self
                    .prediction
                    .as_ref()
                    .is_some_and(|p| p.id == id && p.value.is_some()) =>
            {
                let p = self.prediction.take().unwrap();
                if let Some(action) = self.deferred.take() {
                    return self.defer(action);
                }
                if accepted
                    && p.edit == self.edit
                    && self.can_suggest()
                    && p.token.session_id == self.start.session_id
                    && p.token.turn_version == self.start.turn_version
                {
                    self.suggestion = p.value;
                }
            }
            Msg::GoalWritten(token, result) => return self.goal_written(token, result),
            Msg::GoalJudged(token, verdict) => return self.goal_judged(token, verdict),
            Msg::GoalSubmit(token, directive) => return self.submit_goal(token, directive),
            Msg::Idle(turn, version) => return self.idle(turn, version, None),
            Msg::IdleSynced(turn, version, sync) => return self.idle(turn, version, Some(sync)),
            Msg::Core(core) => match core {
                C::Key(k) => return self.key(k),
                C::Paste(text) => return self.paste(text),
                C::Resize { width, height } => {
                    self.width = width;
                    self.height = height;
                }
                C::AgentEvent(e) => return self.agent_event(e),
                C::StreamEnded => {
                    if let Some(turn) = self.streaming_turn() {
                        return self.idle(turn, self.start.turn_version, None);
                    }
                }
                C::ExternalCancel => return self.defer(Deferred::Quit),
                C::BackgroundNotice(s) => return vec![Effect::Commit(Block::Notice(s))],
                C::M4Wake(w) => {
                    if w.summary.is_empty() {
                        return vec![];
                    }
                    return vec![Effect::Commit(Block::Notice(w.summary))];
                }
                C::ApprovalRequested(_) | C::SingleAskRequested(_) | C::BatchAskRequested(_) => {
                    if self.start.interactive {
                        self.ui.modals.push(core);
                        return self
                            .ui
                            .modals
                            .take_replies()
                            .into_iter()
                            .map(Effect::Reply)
                            .collect();
                    }
                    return vec![Effect::Intent(Intent::Callback(core))];
                }
                C::BannerTick if self.welcome() => self.frame = (self.frame + 1).min(4),
                _ => {}
            },
            _ => {}
        }
        vec![]
    }
}
impl AppModel for Model {
    type Msg = Msg;
    type Effect = Effect;
    fn update(&mut self, msg: Msg) -> Vec<Effect> {
        let target = self.target();
        let dismissed = self.ui.modals.prune();
        let mut fx = if dismissed
            && matches!(target, Target::Approval | Target::Single | Target::Batch)
            && matches!(msg, Msg::Core(CoreMsg::Key(_) | CoreMsg::Paste(_)))
        {
            // A dismissed request still owned this input when it was drawn.
            vec![]
        } else {
            self.transition(msg)
        };
        if !self.ui.after_prepare.is_empty()
            && (!matches!(self.phase, Phase::Preparing(..) | Phase::Starting(..))
                || fx
                    .iter()
                    .any(|effect| matches!(effect, Effect::Cancel | Effect::Quit)))
        {
            fx.splice(..0, self.ui.after_prepare.drain(..).map(Effect::Set));
        }
        if target != self.target() {
            fx.extend(self.stop_capture());
            fx.extend(self.invalidate());
            if !fx.iter().any(|effect| matches!(effect, Effect::Quit)) {
                fx.extend(self.resume_queue());
            }
        }
        self.update_goal_badge();
        fx
    }
    fn desired_height(&self, width: u16, max_height: u16) -> u16 {
        self.layout(width, max_height).0.len() as u16
    }
    fn render(&self, frame: &mut ratatui::Frame<'_>) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let (rows, x, y) = self.layout(area.width, area.height);
        frame.render_widget(ratatui::widgets::Paragraph::new(rows), area);
        frame.set_cursor_position((
            area.x + x.min(area.width - 1),
            area.y + y.min(area.height - 1),
        ));
    }
}
