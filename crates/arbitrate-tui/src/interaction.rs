//! Built-in interactions. Embedders without the product registry retain Host::intent.
use crate::{
    commands,
    distill_modal::{self, DistillModal},
    menu::{self, Choice, Help, Pick, Picker},
    modal::Modals,
    model::{Deferred, Mode, Model},
    msg::{Effect, Setting, Target},
    ports::{
        CommandRequest as Request, CommandResult as Response, Secret, Submission, UpgradeRunOpts,
    },
    render::{Block, truncate_line},
    styles::Palette,
};
use arbitrate_core::{
    i18n::{self, Arg},
    keymap::Action,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct Interaction {
    pub(crate) modals: Modals,
    pub(crate) review: DistillModal,
    help: Option<Help>,
    picker: Option<Picker>,
    review_request: Option<crate::review::Request>,
    branch: Option<crate::input::Editor>,
    secret: Option<(String, Secret)>,
    jobs: BTreeMap<u64, Pending>,
    pub(crate) after_prepare: Vec<Setting>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Session(&'static str),
    Memory,
    Skills,
    Preview,
    ReviewMenu,
    Worktrees,
    Agents,
    Review,
    Save,
    Upgrade,
    Global,
    Other,
}

impl Interaction {
    pub(crate) fn transfer_globals(&mut self, next: &mut Self) -> Vec<Effect> {
        let mut cancel = vec![];
        for (id, pending) in std::mem::take(&mut self.jobs) {
            if matches!(pending, Pending::Upgrade | Pending::Global) {
                next.jobs.insert(id, pending);
            } else {
                cancel.push(Effect::CancelCommand(id));
            }
        }
        cancel
    }
    pub fn inline(&self) -> bool {
        self.picker.as_ref().is_some_and(Picker::is_inline)
    }
    pub fn clear_secret(&mut self) {
        self.secret = None;
    }
    pub fn is_editing(&self, target: Target) -> bool {
        match target {
            Target::Single | Target::Batch => self.modals.is_editing(),
            Target::Memory => self.review.is_editing(),
            Target::Secret | Target::Branch => true,
            _ => false,
        }
    }
    pub fn overlay_cursor(&self, target: Target, width: u16, rows: u16) -> Option<(u16, u16)> {
        if width == 0 || rows == 0 {
            return None;
        }
        let max_x = width.saturating_sub(1);
        match target {
            Target::Secret if rows >= 2 => {
                let (_, secret) = self.secret.as_ref()?;
                let bullets = secret
                    .0
                    .chars()
                    .count()
                    .min(usize::from(width.saturating_sub(2)));
                Some(((2 + bullets).min(usize::from(max_x)) as u16, 1))
            }
            Target::Branch => {
                let editor = self.branch.as_ref()?;
                let prefix = "Compare with branch: ";
                let text = editor.text();
                let cursor = editor.cursor().min(text.len());
                let col = unicode_width::UnicodeWidthStr::width(prefix)
                    + unicode_width::UnicodeWidthStr::width(&text[..cursor]);
                Some((col.min(usize::from(max_x)) as u16, 0))
            }
            _ => None,
        }
    }
    pub fn target(&self) -> Option<Target> {
        self.help
            .as_ref()
            .map(|_| Target::Help)
            .or_else(|| self.modals.target())
            .or_else(|| self.review.target())
            .or_else(|| self.secret.as_ref().map(|_| Target::Secret))
            .or_else(|| self.picker.as_ref().map(|_| Target::Picker))
            .or_else(|| self.branch.as_ref().map(|_| Target::Branch))
    }
    pub fn switch_id(&self) -> Option<u64> {
        self.jobs
            .iter()
            .find_map(|(&id, p)| matches!(p, Pending::Session(_)).then_some(id))
    }
    /// Remove outstanding read-only work before another turn can consume its output.
    pub(crate) fn expire_queries(&mut self) -> Vec<Effect> {
        let mut cancel = Vec::new();
        self.jobs.retain(|id, job| {
            if matches!(
                job,
                Pending::Memory
                    | Pending::Skills
                    | Pending::Preview
                    | Pending::Review
                    | Pending::ReviewMenu
                    | Pending::Worktrees
                    | Pending::Agents
            ) {
                cancel.push(Effect::CancelCommand(*id));
                false
            } else {
                true
            }
        });
        cancel
    }
    pub fn paste(&mut self, target: Target, text: &str) {
        match target {
            Target::Secret => {
                if let Some((_, key)) = &mut self.secret {
                    key.0.extend(text.chars().filter(|c| !c.is_control()));
                }
            }
            Target::Single | Target::Batch => self.modals.paste(text),
            Target::Memory => self.review.paste(text),
            Target::Branch => {
                if let Some(editor) = &mut self.branch {
                    editor.paste(text)
                }
            }
            _ => {}
        }
    }
}
fn notice(s: impl Into<String>) -> Vec<Effect> {
    vec![Effect::Commit(Block::Notice(s.into()))]
}
fn error(s: impl Into<String>) -> Vec<Effect> {
    vec![Effect::Commit(Block::Error(s.into()))]
}
fn blocks(list: Vec<Block>) -> Vec<Effect> {
    list.into_iter().map(Effect::Commit).collect()
}

impl Model {
    pub(crate) fn overlay(&self, width: u16, height: u16) -> Vec<Line<'static>> {
        let ui = &self.ui;
        let palette = Palette::for_theme(self.theme());
        match self.target() {
            Target::Help => ui
                .help
                .as_ref()
                .map(|h| h.lines_with_width(width, height, palette))
                .unwrap_or_default(),
            Target::Picker => ui
                .picker
                .as_ref()
                .map(|p| p.lines_with_width(width, height, palette))
                .unwrap_or_default(),
            Target::Branch => vec![truncate_line(
                &format!(
                    "Compare with branch: {}",
                    ui.branch.as_ref().unwrap().text()
                ),
                width,
                palette.text,
            )],
            Target::Secret => ui
                .secret
                .as_ref()
                .map(|(provider, key)| {
                    let bullets = key
                        .0
                        .chars()
                        .count()
                        .min(usize::from(width.saturating_sub(2)));
                    vec![
                        truncate_line(
                            &format!("{provider} API key · Enter save · Esc cancel"),
                            width,
                            palette.accent,
                        ),
                        Line::from(format!("▌ {}", "•".repeat(bullets))),
                    ]
                })
                .unwrap_or_default(),
            Target::Single | Target::Batch | Target::Approval => {
                ui.modals.lines(width, height, self.theme())
            }
            Target::Memory | Target::Skill => ui.review.lines(width, height, self.theme()),
            _ => vec![],
        }
    }
    pub(crate) fn show_help(&mut self, topic: &str) {
        self.ui.help = Some(Help::new(topic, &self.keys, &self.start.version));
    }
    fn picker_data(&self, tag: &str) -> (Vec<Choice>, &str) {
        let provider = self.start.provider.as_deref().unwrap_or("deepseek");
        let current = match tag {
            "model" => self.start.status.model.as_str(),
            "setup-provider" => provider,
            "effort" if self.start.status.effort.is_empty() => "off",
            "effort" => &self.start.status.effort,
            _ => "",
        };
        let list = match tag {
            "model" => menu::models(provider),
            "skill-name" => {
                let options = self
                    .start
                    .skills
                    .list()
                    .into_iter()
                    .map(|s| Choice {
                        id: s.name.clone(),
                        description: s.description.clone(),
                    })
                    .collect::<Vec<_>>();
                menu::choices(tag, &options)
            }
            _ => menu::choices(tag, &[]),
        };
        (list, current)
    }
    pub(crate) fn inline_picker(&mut self) -> Vec<Effect> {
        let mut fx = vec![];
        if let Some((&id, _)) = self
            .ui
            .jobs
            .iter()
            .find(|(_, job)| **job == Pending::ReviewMenu)
        {
            self.ui.jobs.remove(&id);
            fx.push(Effect::CancelCommand(id));
        }
        if self.editor.text() == "/review "
            && !self.ui.jobs.values().any(|job| *job == Pending::Review)
        {
            self.ui.picker = None;
            let id = self.next_id();
            self.ui.jobs.insert(id, Pending::ReviewMenu);
            fx.push(Effect::Command(id, Request::Review(Default::default())));
            return fx;
        }
        let text = self.editor.text();
        self.ui.picker = menu::picker_request(text).and_then(|(tag, _)| {
            let (choices, current) = self.picker_data(tag);
            if choices.is_empty() {
                return None;
            }
            Picker::inline(tag, choices, current, text)
        });
        fx
    }
    fn open_picker(&mut self, tag: &str) -> Vec<Effect> {
        let (choices, current) = self.picker_data(tag);
        if choices.is_empty() {
            return notice("No known choices. Type the value after the command.");
        }
        self.ui.picker = Some(Picker::new(tag, choices, current));
        vec![]
    }
    pub(crate) fn product_key(&mut self, key: KeyEvent, action: Action) -> Vec<Effect> {
        let target = self.target();
        let height = self.height.saturating_sub(2).max(1);
        let interrupt = action == Action::Interrupt;
        let plain = key.modifiers.is_empty();
        match target {
            Target::Approval | Target::Single | Target::Batch => {
                let quit = self
                    .ui
                    .modals
                    .key_with_interrupt(key, self.width, height, interrupt);
                let mut fx = Vec::new();
                for reply in self.ui.modals.take_replies() {
                    if let Some(batch) = reply.plan_approval() {
                        self.stream.batch_approval = Some(batch)
                    }
                    fx.push(Effect::Reply(reply));
                }
                if quit {
                    fx.extend(self.defer(Deferred::Quit))
                }
                return fx;
            }
            Target::Skill | Target::Memory => {
                let update = self
                    .ui
                    .review
                    .key_with_interrupt(key, self.width, interrupt);
                let mut fx = blocks(update.blocks);
                if let Some(save) = update.save {
                    fx.extend(self.request(Request::Save(Box::new(save))))
                }
                return fx;
            }
            Target::Help => {
                if !interrupt
                    && plain
                    && self
                        .ui
                        .help
                        .as_mut()
                        .is_some_and(|h| h.scroll_with_width(key.code, self.width, height))
                {
                    return vec![];
                }
                self.ui.help = None;
            }
            Target::Secret => {
                let Some((provider, mut secret)) = self.ui.secret.take() else {
                    return vec![];
                };
                if !interrupt && key.code != KeyCode::Esc {
                    if action == Action::Submit || (plain && key.code == KeyCode::Enter) {
                        let key = secret.0.trim().to_owned();
                        drop(secret);
                        if !key.is_empty() {
                            return self.request(Request::Setup {
                                provider,
                                key: Secret(key),
                            });
                        }
                        return notice("No key saved");
                    }
                    match key.code {
                        KeyCode::Backspace | KeyCode::Delete => {
                            secret.0.pop();
                        }
                        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                            crate::ports::zeroize_string(&mut secret.0);
                        }
                        KeyCode::Char(c)
                            if !c.is_control()
                                && (plain || key.modifiers == KeyModifiers::SHIFT) =>
                        {
                            secret.0.push(c)
                        }
                        _ => {}
                    }
                    self.ui.secret = Some((provider, secret));
                }
            }
            Target::Picker => {
                let Some(mut picker) = self.ui.picker.take() else {
                    return vec![];
                };
                if !interrupt && key.code != KeyCode::Esc {
                    match key.code {
                        KeyCode::Up => picker.move_up(),
                        KeyCode::Down => picker.move_down(),
                        _ if action == Action::Submit
                            || plain && matches!(key.code, KeyCode::Enter | KeyCode::Tab) =>
                        {
                            let Some(pick) = picker.accept() else {
                                return vec![Effect::Bell];
                            };
                            if picker.is_inline() {
                                self.editor.set(String::new());
                                self.refresh();
                            }
                            return match pick {
                                Pick::Run(id) => match picker.purpose() {
                                    "setup-provider" => {
                                        self.ui.secret = Some((id, Secret(String::new())));
                                        vec![]
                                    }
                                    "help-topic" => {
                                        self.show_help(&id);
                                        vec![]
                                    }
                                    "review" => {
                                        if let Some(target) = crate::review::Request::select(&id) {
                                            return self.review_target(target);
                                        }
                                        self.ui.branch = Some(Default::default());
                                        vec![]
                                    }
                                    tag => self.defer(Deferred::Command(format!("/{tag} {id}"))),
                                },
                                Pick::Fill(text) => {
                                    self.editor.set(text);
                                    self.after_edit()
                                }
                            };
                        }
                        _ if picker.is_inline() => {
                            let before = self.editor.text().to_owned();
                            self.editor.key(key, self.width);
                            if self.editor.text() != before {
                                return self.after_edit();
                            }
                        }
                        _ => {}
                    }
                    self.ui.picker = Some(picker);
                }
            }
            Target::Branch => {
                if !interrupt && key.code != KeyCode::Esc {
                    let editor = self.ui.branch.as_mut().unwrap();
                    if action == Action::Submit {
                        return match crate::review::Target::branch(&editor.expanded().0) {
                            Ok(target) => {
                                self.ui.branch = None;
                                self.review_target(target)
                            }
                            Err(e) => error(e),
                        };
                    }
                    editor.key(key, self.width);
                } else {
                    self.ui.branch = None;
                }
            }
            Target::Chat => {}
        }
        if interrupt {
            return self.defer(Deferred::Quit);
        }
        vec![]
    }

    fn request(&mut self, request: Request) -> Vec<Effect> {
        let pending = match &request {
            Request::Session(verb) => Pending::Session(verb),
            Request::DistillMemory => Pending::Memory,
            Request::DistillSkills { preview: false } => Pending::Skills,
            Request::DistillSkills { preview: true } => Pending::Preview,
            Request::Review(_) => Pending::Review,
            Request::Worktrees => Pending::Worktrees,
            Request::Agents(_) => Pending::Agents,
            Request::Save(_) => Pending::Save,
            Request::Upgrade(_) => Pending::Upgrade,
            Request::Setup { .. } | Request::Language(_) | Request::RefreshModels => {
                Pending::Global
            }
            _ => Pending::Other,
        };
        let mut effects = if matches!(pending, Pending::Session(_)) {
            self.ui.expire_queries()
        } else {
            vec![]
        };
        if matches!(pending, Pending::Worktrees | Pending::Agents) {
            self.ui.jobs.retain(|id, job| {
                if *job == pending {
                    effects.push(Effect::CancelCommand(*id));
                    false
                } else {
                    true
                }
            });
        }
        let id = self.next_id();
        self.ui.jobs.insert(id, pending);
        effects.push(Effect::Command(id, request));
        effects
    }
    fn review_target(&mut self, target: crate::review::Target) -> Vec<Effect> {
        let Some(mut req) = self.ui.review_request.take() else {
            return error("stale review selection");
        };
        req.target = target;
        self.request(Request::Review(req))
    }
    pub(crate) fn completed(&mut self, id: u64, result: Result<Response, String>) -> Vec<Effect> {
        let Some(job) = self.ui.jobs.remove(&id) else {
            return vec![];
        };
        match (job, result) {
            (Pending::ReviewMenu, result) => {
                // A non-repository may yield a directory prompt. Completion
                // must never submit it without explicit user confirmation.
                if self.editor.text() == "/review "
                    && let Ok(Response::Review(crate::review::Outcome::Choices(choices))) = result
                {
                    self.ui.review_request = Some(Default::default());
                    self.ui.picker = Picker::inline("review", choices, "", self.editor.text());
                }
                vec![]
            }
            (Pending::Memory, Err(e)) => {
                blocks(self.ui.review.memory_done(Err(e), &self.start.skills))
            }
            (Pending::Skills, Err(e)) => blocks(self.ui.review.skill_done(Err(e))),
            (Pending::Save, Err(e)) => blocks(self.ui.review.saved(Err(e))),
            (Pending::Session(_), Err(e)) => {
                let mut effects = error(e);
                effects.extend(self.goal_switch_failed());
                effects
            }
            (_, Err(e)) => error(e),
            (_, Ok(Response::Blocks(out))) => blocks(out),
            (_, Ok(Response::Review(crate::review::Outcome::Choices(choices)))) => {
                self.ui.picker = Some(Picker::new("review", choices, ""));
                vec![]
            }
            (_, Ok(Response::Review(crate::review::Outcome::Prompt { text, notice: hint }))) => {
                let mut fx = hint.map(notice).unwrap_or_default();
                fx.extend(self.steer_text(text));
                fx
            }
            (_, Ok(Response::Memory(list))) => {
                blocks(self.ui.review.memory_done(Ok(list), &self.start.skills))
            }
            (_, Ok(Response::Skills(list, rejected))) => {
                blocks(self.ui.review.skill_done(Ok((list, rejected))))
            }
            (_, Ok(Response::Saved(path))) => blocks(self.ui.review.saved(Ok(path))),
            (_, Ok(Response::Submit(text))) => self.steer_text(text),
            (Pending::Session(command), Ok(Response::Switch(start, warnings))) => {
                self.defer(Deferred::ProductSwitch {
                    start,
                    command,
                    warnings,
                })
            }
            _ => error("Unexpected session response"),
        }
    }

    fn steer_text(&mut self, text: String) -> Vec<Effect> {
        self.send_or_queue(
            Submission {
                text,
                ..Default::default()
            },
            true,
        )
    }
    fn use_skill(&mut self, args: &str) -> Vec<Effect> {
        let mut tokens = args.split_whitespace().skip(1);
        let Some(name) = tokens.next() else {
            return error("/skill use: missing skill name");
        };
        if self.start.skills.is_empty() {
            return error("/skill use: no skills loaded");
        }
        if self.start.skills.get(name).is_none() {
            let names = self
                .start
                .skills
                .list()
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return error(format!(
                "/skill use: {name:?} not found. Available: {names}"
            ));
        }
        let task = tokens.collect::<Vec<_>>().join(" ");
        self.steer_text(if task.is_empty() {
            format!("Please use the {name:?} skill.")
        } else {
            format!("Please use the {name:?} skill for the following task:\n\n{task}")
        })
    }

    pub(crate) fn command(&mut self, text: String) -> Vec<Effect> {
        let (name, args) = text
            .split_once(char::is_whitespace)
            .map_or((text.as_str(), ""), |(n, a)| (n, a.trim()));
        let Some(spec) = commands::lookup(name) else {
            return notice(i18n::t("cmd.unknown", &[name.into()]));
        };
        if spec.idle && self.busy() {
            return notice(format!("{name}: wait for the current turn to finish"));
        }
        let words = || {
            args.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let mode = self.start.status.mode;
        match spec.name {
            "/exit" => self.defer(Deferred::Quit),
            "/plan" => vec![Effect::ChangeMode(
                if matches!(mode, Mode::Analyze | Mode::Execute) {
                    Mode::Ask
                } else {
                    Mode::Analyze
                },
            )],
            "/yolo" => vec![Effect::ChangeMode(if mode == Mode::Yolo {
                Mode::Ask
            } else {
                Mode::Yolo
            })],
            "/keys" => {
                self.show_help("keys");
                vec![]
            }
            "/help" | "/model" | "/effort" if args.is_empty() => {
                self.open_picker(spec.picker.expect("picker command"))
            }
            "/help" => {
                self.show_help(args);
                vec![]
            }
            "/setup" => {
                // A delayed review must never redirect API-key input.
                let mut fx = self.ui.expire_queries();
                fx.extend(self.open_picker("setup-provider"));
                fx
            }
            "/model" if args.eq_ignore_ascii_case("refresh") => {
                self.request(Request::RefreshModels)
            }
            "/model" => self.set_for_next_turn(Setting::Model(args.into())),
            "/effort" => {
                let mut value = args.to_ascii_lowercase();
                match value.as_str() {
                    "none" | "off" => value.clear(),
                    "high" | "max" => {}
                    _ => return error(spec.usage),
                }
                self.set_for_next_turn(Setting::Effort(value))
            }
            "/lang" if args.is_empty() => notice(i18n::t("lang.status", &[Arg::Str(i18n::lang())])),
            "/lang" => {
                let lang = i18n::normalize(args);
                if lang.is_empty() {
                    return error(i18n::t("lang.unsupported", &[args.into()]));
                }
                self.request(Request::Language(lang))
            }
            "/diagnose" => self.request(Request::Diagnose {
                mode,
                theme: self.theme(),
            }),
            "/clear" | "/branch" | "/compact" => {
                if self.defer_goal_switch(spec.name) {
                    vec![]
                } else {
                    self.request(Request::Session(spec.name))
                }
            }
            "/steer" if !args.is_empty() => self.steer_text(args.into()),
            "/steer" if self.steer.is_some() => notice("already steering"),
            "/steer" => match self.queue.take() {
                None => error("steer: nothing to steer"),
                Some(queued) => self.send_or_queue(queued, true),
            },
            "/skill" if args.split_whitespace().next() == Some("use") => self.use_skill(args),
            "/hooks" => {
                let mut args = words();
                if args.is_empty() {
                    args.push("list".into());
                }
                self.request(Request::Buffered {
                    verb: spec.name[1..].into(),
                    args,
                })
            }
            "/memory" | "/skill" => self.request(Request::Buffered {
                verb: spec.name[1..].into(),
                args: words(),
            }),
            "/skills" if args == "--used" => self.request(Request::SkillsUsed),
            "/skills" => {
                if self.start.skills.is_empty() {
                    return notice("no skills loaded");
                }
                notice(
                    self.start
                        .skills
                        .list()
                        .iter()
                        .map(|s| format!("{} ({}) — {}", s.name, s.source, s.description))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
            "/checkpoints" | "/undo" | "/redo" | "/restore" => self.request(Request::Checkpoint {
                verb: spec.name,
                args: words(),
            }),
            "/review" | "/code-review" if self.ui.jobs.values().any(|p| *p == Pending::Review) => {
                notice("review already in progress")
            }
            "/review" | "/code-review" => match crate::review::Request::parse(spec.name, args) {
                Ok(req) => {
                    self.ui.review_request = Some(req.clone());
                    self.request(Request::Review(req))
                }
                Err(e) => error(e),
            },
            "/goal" => self.goal_command(args),
            "/worktrees" => self.request(Request::Worktrees),
            "/agents" => {
                let mut show_all = false;
                let mut query = None;
                for tok in args.split_whitespace() {
                    match tok {
                        "--all" | "-a" => show_all = true,
                        "types" => {
                            query = Some(crate::ports::AgentsQuery::Types);
                            break;
                        }
                        other => {
                            return error(format!(
                                "/agents: unknown arg {other} (only --all / -a / types)"
                            ));
                        }
                    }
                }
                let query = query.unwrap_or(if show_all {
                    crate::ports::AgentsQuery::All
                } else {
                    crate::ports::AgentsQuery::Session
                });
                self.request(Request::Agents(query))
            }
            "/upgrade" => {
                if self.ui.jobs.values().any(|p| *p == Pending::Upgrade) {
                    return notice("upgrade already in progress");
                }
                let mut opts = UpgradeRunOpts::default();
                for flag in args.split_whitespace() {
                    match flag {
                        "--force" | "-force" => opts.allow_dev = true,
                        "--dry-run" | "-dry-run" => opts.dry_run = true,
                        _ => return error(spec.usage),
                    }
                }
                let mut fx = notice("checking for upgrades…");
                fx.extend(self.request(Request::Upgrade(opts)));
                fx
            }
            "/distill" => {
                let preview = match distill_modal::parse_args(args) {
                    Ok(p) => p,
                    Err(e) => return error(e),
                };
                if self.ui.jobs.values().any(|p| {
                    matches!(
                        p,
                        Pending::Memory | Pending::Skills | Pending::Preview | Pending::Save
                    )
                }) {
                    return notice("distillation already in progress");
                }
                let mut fx = vec![];
                if !preview {
                    fx.extend(self.request(Request::DistillMemory))
                }
                fx.extend(self.request(Request::DistillSkills { preview }));
                fx
            }
            _ => error(spec.usage),
        }
    }
    fn set_for_next_turn(&mut self, setting: Setting) -> Vec<Effect> {
        if matches!(
            self.phase,
            crate::model::Phase::Preparing(..) | crate::model::Phase::Starting(..)
        ) {
            // Images and documents are already being prepared for this model.
            self.ui
                .after_prepare
                .retain(|s| std::mem::discriminant(s) != std::mem::discriminant(&setting));
            self.ui.after_prepare.push(setting);
            return vec![];
        }
        vec![Effect::Set(setting)]
    }
    pub(crate) fn setting_changed(
        &mut self,
        setting: Setting,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        if let Err(e) = result {
            return error(e);
        }
        match setting {
            Setting::Model(id) => {
                self.start.status.model.clone_from(&id);
                notice(format!("model: {id}"))
            }
            Setting::Effort(value) => {
                self.start.status.effort.clone_from(&value);
                notice(format!(
                    "effort: {}",
                    if value.is_empty() { "off" } else { &value }
                ))
            }
        }
    }
}
