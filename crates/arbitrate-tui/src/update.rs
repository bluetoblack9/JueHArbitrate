//! Synchronous state transitions. Only the driver owns terminal and session handles.
use crate::{
    elm::{AppModel, CoreMsg},
    model::{Deferred, Mode, Model, Phase, PredictionState},
    msg::{Effect, Intent, Msg, Target},
    ports::Submission,
    render::Block,
};
use arbitrate_agent::Event;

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
        !self.busy()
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
            Deferred::Command(text) => fx.push(Effect::Intent(Intent::Command(text))),
            Deferred::Quit => fx.push(Effect::Quit),
            Deferred::Switch(s) => {
                if matches!(self.phase, Phase::Streaming) {
                    self.deferred = Some(Deferred::Switch(s));
                    fx.push(Effect::Cancel);
                    return fx;
                }
                if self.busy() {
                    fx.push(Effect::Cancel)
                }
                let mut new = Self::new(*s);
                new.seq = self.seq;
                new.now = self.now;
                new.width = self.width;
                new.height = self.height;
                *self = new;
                fx.extend(self.scan());
            }
            Deferred::Send(s) => {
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
    fn idle(&mut self, version: u64) -> Vec<Effect> {
        if !matches!(self.phase, Phase::Streaming) {
            return vec![];
        }
        self.phase = Phase::Idle;
        self.start.turn_version = version;
        let view = self.view();
        let mut fx: Vec<_> = self
            .stream
            .close(self.now, view)
            .into_iter()
            .map(Effect::Commit)
            .collect();
        if let Some(action) = self.deferred.take() {
            fx.extend(self.defer(action));
            return fx;
        }
        let was_steer = self.steer.is_some();
        if self.interrupted {
            fx.push(Effect::Commit(Block::Notice("↰ interrupted".into())));
            if self.editor.text().is_empty()
                && self.target() == Target::Chat
                && let Some(last) = self.last.clone()
            {
                fx.extend(self.stop_capture());
                self.restore(last);
            }
        } else if let Some(s) = self.steer.take().or_else(|| self.queue.take()) {
            let notice = if was_steer {
                "↪ steered".to_owned()
            } else {
                format!("↪ {}", crate::key_handler::preview(&s.text))
            };
            self.queue = None;
            fx.push(Effect::Commit(Block::Notice(notice)));
            fx.extend(self.defer(Deferred::Send(s)));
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
        fx
    }
    fn failure(&mut self, s: Submission, why: String) -> Vec<Effect> {
        self.phase = Phase::Idle;
        let mut fx = vec![Effect::Commit(Block::Error(why))];
        if self.editor.text().is_empty() && self.target() == Target::Chat {
            fx.extend(self.stop_capture());
            self.restore(s);
        }
        if let Some(next) = self.steer.take().or_else(|| self.queue.take()) {
            self.queue = None;
            fx.extend(self.defer(Deferred::Send(next)));
        }
        fx
    }
    fn agent_event(&mut self, event: Event) -> Vec<Effect> {
        if !matches!(self.phase, Phase::Streaming) {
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
        if matches!(self.deferred, Some(Deferred::Quit))
            && !matches!(msg, Msg::Recorded(..) | Msg::Failed(_))
        {
            return vec![];
        }
        match msg {
            Msg::Start => return self.scan(),
            Msg::Time(now, utc) => {
                self.now = now;
                self.start.status.unix_seconds = utc;
            }
            Msg::Keys(k) => self.keys = k,
            Msg::Usage(u) => self.start.usage = u,
            Msg::PlanPanel(lines) => self.plan_panel = lines,
            Msg::Panel(target, lines) => return self.panel(target, lines),
            Msg::Switch(start) => return self.defer(Deferred::Switch(start)),
            Msg::Failed(err) => return vec![Effect::Commit(Block::Error(err)), Effect::Quit],
            Msg::Scanned(id, paths) if self.scan == id => {
                self.paths.install(paths, self.editor.text())
            }
            Msg::Captured(id, result) => return self.captured(id, result),
            Msg::ModeChanged(mode, result) => match result {
                Ok(()) => {
                    self.start.status.mode = mode;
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
                        self.phase = Phase::Streaming;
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
            Msg::Idle(version) => return self.idle(version),
            Msg::Core(core) => match core {
                C::Key(k) => return self.key(k),
                C::Paste(text) => return self.paste(text),
                C::Resize { width, height } => {
                    self.width = width;
                    self.height = height;
                }
                C::AgentEvent(e) => return self.agent_event(e),
                C::StreamEnded => return self.idle(self.start.turn_version),
                C::ExternalCancel => return self.defer(Deferred::Quit),
                C::BackgroundNotice(s) => return vec![Effect::Commit(Block::Notice(s))],
                C::M4Wake(w) => return vec![Effect::Commit(Block::Notice(w.summary))],
                C::ApprovalRequested(_) | C::SingleAskRequested(_) | C::BatchAskRequested(_) => {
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
        self.transition(msg)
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
