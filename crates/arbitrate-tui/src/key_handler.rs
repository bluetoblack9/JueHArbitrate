//! Single-consumer key routing. Modal input never falls through to the chat editor.
use crate::{
    filepicker::MenuAction,
    keynorm,
    model::{Deferred, Mode, Model, Phase},
    msg::{Effect, Intent, Target},
    paste,
    ports::{Clipboard, Submission},
    render::Block,
};
use arbitrate_core::keymap::Action;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

pub(crate) fn preview(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect()
}

impl Model {
    pub(crate) fn refresh(&mut self) {
        self.paths.update(self.editor.text());
        self.commands.update(self.editor.text());
    }
    fn argument_picker(&self) -> Option<&str> {
        let name = self.editor.text().strip_suffix(' ')?;
        self.start
            .commands
            .iter()
            .find(|c| c.name == name || c.aliases.iter().any(|a| a == name))?
            .picker
            .as_deref()
    }
    pub(crate) fn after_edit(&mut self) -> Vec<Effect> {
        self.refresh();
        let mut fx = self.invalidate();
        if self.start.interactive {
            fx.extend(self.inline_picker());
            return fx;
        }
        if let Some(tag) = self.argument_picker() {
            fx.push(Effect::Intent(Intent::Picker(tag.to_owned())));
        }
        fx
    }
    pub(crate) fn restore(&mut self, s: Submission) {
        self.editor.set(s.text);
        for (range, path) in s.images.into_iter().rev() {
            self.editor.replace(range.clone(), "");
            self.editor.image_at(range.start, path);
        }
        self.refresh()
    }
    pub(crate) fn stop_capture(&mut self) -> Vec<Effect> {
        self.more_pastes.clear();
        if self.capture.take().is_some() {
            vec![Effect::CancelCapture]
        } else {
            vec![]
        }
    }
    pub(crate) fn paste(&mut self, text: String) -> Vec<Effect> {
        if self.ui.switch_id().is_some() {
            return vec![];
        }
        let target = self.target();
        if self.ui.target() == Some(target) && !text.is_empty() {
            if target == Target::Picker && self.ui.inline() {
                self.editor.paste(&text);
                return self.after_edit();
            }
            self.ui.paste(target, &text);
            return vec![];
        }
        let editable = if self.ui.target() == Some(target) {
            self.ui.is_editing(target)
        } else {
            target.editable()
        };
        if !editable {
            return vec![];
        }
        if self.capture.is_some() {
            self.more_pastes.push_back(text);
            return vec![];
        }
        if text.is_empty() {
            if target == Target::Secret {
                return vec![];
            }

            let id = self.next_id();
            self.capture = Some((id, target, self.editor.cursor()));
            let mut fx = self.invalidate();
            fx.push(Effect::Capture(id));
            return fx;
        }
        if target != Target::Chat {
            return vec![Effect::Intent(Intent::Paste(
                target,
                Clipboard::Text(text.replace("\r\n", "\n").replace('\r', "\n")),
            ))];
        }
        self.editor.paste(&text);
        self.after_edit()
    }
    pub(crate) fn captured(&mut self, id: u64, value: Option<Clipboard>) -> Vec<Effect> {
        let Some((active, target, at)) = self.capture else {
            return vec![];
        };
        if id != active || target != self.target() {
            return vec![];
        }
        self.capture = None;
        let mut fx = vec![];
        if let Some(data) = value {
            if target == Target::Chat {
                match data {
                    Clipboard::Image(path) => self.editor.image_at(at, path),
                    Clipboard::Text(s) => self.editor.paste_at(at, &s),
                }
                fx.extend(self.after_edit())
            } else if self.ui.target() == Some(target) {
                if let Clipboard::Text(s) = data {
                    self.ui.paste(target, &s)
                }
            } else {
                fx.push(Effect::Intent(Intent::Paste(target, data)))
            }
        }
        while self.capture.is_none()
            && let Some(next) = self.more_pastes.pop_front()
        {
            fx.extend(self.paste(next));
        }
        fx
    }
    pub(crate) fn key(&mut self, raw: KeyEvent) -> Vec<Effect> {
        let mut fx = vec![];
        let target = self.target();
        if self.start.log_keys && target != Target::Secret {
            fx.push(Effect::Log(raw))
        }
        if raw.kind == KeyEventKind::Release {
            return fx;
        }
        let k = keynorm::canonical(raw);
        let action = self.keys.resolve(&keynorm::normalize(k));
        if self.ui.target() == Some(target) {
            if target != Target::Help && paste::clipboard_key(k) {
                fx.extend(self.paste(String::new()));
            } else {
                fx.extend(self.product_key(k, action));
            }
            return fx;
        }
        if let Some(id) = self.ui.switch_id() {
            if action == Action::Interrupt {
                fx.extend(self.defer(Deferred::Quit));
            } else if action == Action::Cancel {
                fx.push(Effect::CancelCommand(id));
                fx.extend(self.cancel_goal());
            }
            return fx;
        }
        if target == Target::Help {
            self.panels.remove(&Target::Help);
            fx.push(Effect::Intent(Intent::Key(target, raw)));
            if action == Action::Interrupt {
                fx.extend(self.defer(Deferred::Quit))
            }
            return fx;
        }
        if paste::clipboard_key(k) {
            fx.extend(self.paste(String::new()));
            return fx;
        }
        if target == Target::Picker
            && k.code == KeyCode::Backspace
            && k.modifiers.is_empty()
            && self.editor.cursor() == self.editor.text().len()
            && self.argument_picker().is_some()
        {
            self.panels.remove(&target);
            self.editor.key(k, self.width);
            fx.extend(self.after_edit());
            return fx;
        }
        if target != Target::Chat {
            fx.push(Effect::Intent(Intent::Key(target, raw)));
            return fx;
        }
        if self.deferred.is_some() && matches!(action, Action::Submit | Action::Steer) {
            return fx;
        }
        let old = self.editor.text().to_owned();
        let mut menu = self.paths.key(&mut self.editor, k);
        if menu == MenuAction::Pass {
            let menu_key = if action == Action::Submit {
                KeyEvent::from(KeyCode::Enter)
            } else {
                k
            };
            menu = self.commands.key(&mut self.editor, menu_key);
        }
        if menu != MenuAction::Pass {
            if old != self.editor.text() {
                fx.extend(self.stop_capture());
                fx.extend(self.invalidate());
                self.refresh()
            }
            match menu {
                MenuAction::Bell => fx.push(Effect::Bell),
                MenuAction::Dispatch(s) => fx.extend(self.defer(Deferred::Command(s))),
                MenuAction::Picker(_) if self.start.interactive => fx.extend(self.inline_picker()),
                MenuAction::Picker(s) => fx.push(Effect::Intent(Intent::Picker(s))),
                _ => {}
            }
            return fx;
        }
        match action {
            Action::Interrupt => fx.extend(self.defer(Deferred::Quit)),
            Action::Cancel => fx.extend(self.interrupt()),
            Action::ClearScreen => fx.push(Effect::Clear),
            Action::ToggleReasoning => self.show_reasoning = !self.show_reasoning,
            Action::ToggleHelp if old.is_empty() && self.start.interactive => self.show_help("all"),
            Action::ToggleHelp if old.is_empty() => fx.push(Effect::Intent(Intent::Help)),
            Action::CycleMode => fx.push(Effect::ChangeMode(match self.start.status.mode {
                Mode::Ask => Mode::Analyze,
                Mode::Analyze | Mode::Execute => Mode::Yolo,
                Mode::Yolo => Mode::Ask,
            })),
            Action::Submit | Action::Steer => {
                if self.start.legacy
                    && paste::legacy_enter(raw, self.last_text.map(|t| self.now.saturating_sub(t)))
                {
                    self.editor.legacy_newline();
                } else {
                    fx.extend(self.submit(action == Action::Steer));
                    return fx;
                }
            }
            Action::HistoryPrev if self.editor.history_up() => {}
            Action::HistoryNext if self.editor.history_down() => {}
            _ if k.code == KeyCode::Tab
                && k.modifiers.is_empty()
                && old.is_empty()
                && self.suggestion.is_some() =>
            {
                self.editor.set(self.suggestion.take().unwrap())
            }
            _ => {
                self.editor.key(k, self.width);
                if matches!(k.code, KeyCode::Char(_)) && old != self.editor.text() {
                    self.last_text = Some(self.now)
                }
            }
        }
        if old != self.editor.text() {
            fx.extend(self.stop_capture());
            fx.extend(self.after_edit());
        }
        fx
    }
    fn submit(&mut self, steer: bool) -> Vec<Effect> {
        let mut fx = self.invalidate();
        fx.extend(self.stop_capture());
        let (text, mut images) = self.editor.expanded();
        let trim = text.len() - text.trim_start().len();
        let end = text
            .trim_end()
            .len()
            .max(trim)
            .max(images.last().map_or(0, |(range, _)| range.end));
        let text = text[trim..end].to_owned();
        for (r, _) in &mut images {
            r.start -= trim;
            r.end -= trim
        }
        if text.is_empty() {
            if self.queue.take().is_some() || self.steer.is_some() {
                self.steer = None;
                fx.push(Effect::Commit(Block::Notice("↰ queue withdrawn".into())))
            }
            return fx;
        }
        let name = text.split_whitespace().next().unwrap();
        let command = self
            .start
            .commands
            .iter()
            .any(|c| c.name == name || c.aliases.iter().any(|a| a == name));
        if !command && name.starts_with('/') && !self.start.commands.is_empty() {
            use arbitrate_core::i18n::{self, Arg};
            self.editor.set(String::new());
            self.refresh();
            self.last_text = None;
            fx.push(Effect::Commit(Block::Notice(i18n::t(
                "cmd.unknown",
                &[Arg::Str(name.into())],
            ))));
            return fx;
        }
        // Keep edits as a draft while the interrupted stream drains.
        if self.interrupted && !steer && !command {
            return fx;
        }
        self.editor.set(String::new());
        self.refresh();
        self.last_text = None;
        if command {
            fx.extend(self.defer(Deferred::Command(text)));
            return fx;
        }
        let submission = Submission { text, images };
        fx.extend(self.send_or_queue(submission, steer));
        fx
    }

    pub(crate) fn send_or_queue(&mut self, submission: Submission, steer: bool) -> Vec<Effect> {
        let mut fx = vec![];
        if !self.busy() && self.goal.writing() {
            if steer {
                self.steer = Some(submission);
            } else {
                self.queue = Some(submission);
            }
            return fx;
        }
        if self.busy() {
            if steer {
                self.steer = Some(submission);
                self.interrupted = false;
                fx.push(Effect::Cancel);
                if matches!(self.phase, Phase::Preparing(..)) {
                    self.phase = Phase::Idle;
                    self.queue = None;
                    let s = self.steer.take().unwrap();
                    fx.extend(self.defer(Deferred::Send(s)));
                }
            } else {
                self.queue = Some(submission)
            }
        } else {
            fx.extend(self.manual_goal_turn());
            fx.extend(self.defer(Deferred::Send(submission)))
        }
        fx
    }
    fn interrupt(&mut self) -> Vec<Effect> {
        let mut fx = self.invalidate();
        fx.extend(self.ui.expire_queries());
        if self.prediction.is_some() {
            // A pending write can still honor cancellation before touching disk.
            // Keep its state until the host acknowledges completion.
            fx.push(Effect::CancelPrediction);
        }
        fx.extend(self.stop_capture());
        if matches!(
            self.deferred,
            Some(Deferred::Send(_) | Deferred::Command(_))
        ) {
            let pending = self.deferred.take();
            if self.editor.text().is_empty() {
                match pending {
                    Some(Deferred::Send(s)) => self.restore(s),
                    Some(Deferred::Command(s)) => {
                        self.editor.set(s);
                        self.refresh();
                    }
                    _ => {}
                }
            }
        }
        if !self.busy() {
            if self.goal.writing() {
                self.steer = None;
                if let Some(s) = self.queue.take()
                    && self.editor.text().is_empty()
                {
                    self.restore(s);
                }
            }
            fx.extend(self.cancel_goal());
            return fx;
        }
        fx.extend([Effect::Revoke, Effect::Cancel]);
        self.steer = None;
        if let Some(s) = self.queue.take() {
            self.restore(s)
        }
        match &self.phase {
            Phase::Preparing(_, s) | Phase::Starting(_, s) => {
                if self.editor.text().is_empty() {
                    self.restore(s.clone())
                }
                self.phase = Phase::Idle;
            }
            Phase::Streaming(_) => self.interrupted = true,
            _ => {}
        }
        fx.extend(self.cancel_goal());
        fx
    }
}
