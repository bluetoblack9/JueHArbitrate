//! Inline review of independently returned memory and skill distillations.

use std::{collections::VecDeque, fmt, path::PathBuf};

use arbitrate_agent::{
    distill::Candidate,
    skilldistill::{
        GateResult, REJECT_THRESHOLD, Rejection, SkillCandidate, nearest_skill, render_skill_md,
    },
};
use arbitrate_state::skill::SkillSet;
use crossterm::event::{KeyCode as Code, KeyEvent, KeyEventKind, KeyModifiers as Mods};
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{
    input::Editor,
    keynorm::canonical,
    markdown::{ThemeKind, render_markdown},
    msg::Target,
    render::{Block, plain_lines, sanitize},
    styles::Palette,
};

const PREVIEW_LINES: usize = 20;

#[derive(Default)]
pub struct DistillModal {
    active: Option<Review>,
    pending: VecDeque<Review>,
}

pub enum DistillSave {
    Memory(Candidate),
    Skill(SkillCandidate),
}

impl fmt::Debug for DistillSave {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(_) => f.debug_tuple("Memory").finish_non_exhaustive(),
            Self::Skill(_) => f.debug_tuple("Skill").finish_non_exhaustive(),
        }
    }
}

#[derive(Default)]
pub struct ReviewUpdate {
    pub save: Option<DistillSave>,
    pub blocks: Vec<Block>,
}

enum Item {
    Memory(Candidate, Option<String>),
    Skill(SkillCandidate),
}

#[derive(Default)]
enum Interaction {
    #[default]
    Review,
    Edit(Editor),
    Saving {
        skip_remaining: bool,
    },
}

#[derive(Default)]
struct Review {
    items: Vec<Item>,
    saved: usize,
    dropped: usize,
    scroll: usize,
    interaction: Interaction,
}

impl Review {
    fn current(&self) -> &Item {
        &self.items[self.saved + self.dropped]
    }

    fn target(&self) -> Target {
        match self.items[0] {
            Item::Memory(..) => Target::Memory,
            Item::Skill(_) => Target::Skill,
        }
    }

    fn label(&self) -> &'static str {
        match self.target() {
            Target::Memory => "memory",
            _ => "skill",
        }
    }

    fn opened(&self) -> Block {
        Block::Notice(format!(
            "  · {} distill: {} candidate(s) ready to review",
            self.label(),
            self.items.len(),
        ))
    }

    fn start_save(&mut self, save: DistillSave) -> ReviewUpdate {
        self.interaction = Interaction::Saving {
            skip_remaining: false,
        };
        ReviewUpdate {
            save: Some(save),
            blocks: Vec::new(),
        }
    }

    fn advance(&mut self, saved: bool) {
        if saved {
            self.saved += 1;
        } else {
            self.dropped += 1;
        }
        self.interaction = Interaction::Review;
        self.scroll = 0;
    }
}

impl DistillModal {
    pub fn target(&self) -> Option<Target> {
        self.active.as_ref().map(Review::target)
    }

    pub fn saving(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|review| matches!(review.interaction, Interaction::Saving { .. }))
    }

    pub fn memory_done(
        &mut self,
        result: Result<Vec<Candidate>, String>,
        skills: &SkillSet,
    ) -> Vec<Block> {
        match result {
            Err(error) => vec![Block::Error(format!("  ! memory distill failed: {error}"))],
            Ok(candidates) if candidates.is_empty() => vec![Block::Notice(
                "  · memory distill: found nothing project-specific worth saving".into(),
            )],
            Ok(candidates) => {
                let items = candidates.into_iter().map(|candidate| {
                    let description = format!("{} {}", candidate.name, candidate.tagline);
                    let overlap = nearest_skill(&description, &candidate.content, skills)
                        .filter(|(_, score)| *score >= REJECT_THRESHOLD)
                        .map(|(name, _)| name);
                    Item::Memory(candidate, overlap)
                });
                vec![self.enqueue(items.collect())]
            }
        }
    }

    pub fn skill_done(
        &mut self,
        result: Result<(Vec<SkillCandidate>, Vec<Rejection>), String>,
    ) -> Vec<Block> {
        let (candidates, rejected) = match result {
            Ok(result) => result,
            Err(error) => return vec![Block::Error(format!("  ! skill distill failed: {error}"))],
        };
        let mut blocks: Vec<_> = rejected.iter().map(rejection_notice).collect();
        if !candidates.is_empty() {
            blocks.push(self.enqueue(candidates.into_iter().map(Item::Skill).collect()));
        } else if blocks.is_empty() {
            blocks.push(Block::Notice(
                "  · skill distill: no reusable procedure found in this session".into(),
            ));
        }
        blocks
    }

    fn enqueue(&mut self, items: Vec<Item>) -> Block {
        let review = Review {
            items,
            ..Default::default()
        };
        if let Some(active) = &self.active {
            let block = Block::Notice(format!(
                "  · {} distill: {} candidate(s) queued behind the {} review",
                review.label(),
                review.items.len(),
                active.label(),
            ));
            self.pending.push_back(review);
            block
        } else {
            let block = review.opened();
            self.active = Some(review);
            block
        }
    }

    pub fn is_editing(&self) -> bool {
        matches!(
            self.active,
            Some(Review {
                interaction: Interaction::Edit(_),
                ..
            })
        )
    }

    pub fn key(&mut self, key: KeyEvent, width: u16) -> ReviewUpdate {
        let canonical_key = canonical(key);
        let interrupt = matches!(
            (canonical_key.code, canonical_key.modifiers),
            (Code::Char('c' | 'C'), Mods::CONTROL)
        );
        self.key_with_interrupt(key, width, interrupt)
    }

    pub fn key_with_interrupt(
        &mut self,
        key: KeyEvent,
        width: u16,
        interrupt: bool,
    ) -> ReviewUpdate {
        let Some(review) = &mut self.active else {
            return ReviewUpdate::default();
        };
        if key.kind == KeyEventKind::Release {
            return ReviewUpdate::default();
        }
        let key = canonical(key);
        let escape = (key.code, key.modifiers) == (Code::Esc, Mods::NONE);
        let choice = match key.code {
            Code::Char(value) if (key.modifiers - Mods::SHIFT).is_empty() => {
                Some(value.to_ascii_lowercase())
            }
            _ => None,
        };

        if let Interaction::Saving { skip_remaining } = &mut review.interaction {
            *skip_remaining |= interrupt || escape || choice == Some('q');
            return ReviewUpdate::default();
        }
        if interrupt {
            return ReviewUpdate {
                blocks: self.finish(),
                ..Default::default()
            };
        }
        if let Interaction::Edit(editor) = &mut review.interaction {
            match (key.code, key.modifiers, key.kind) {
                (Code::Esc, Mods::NONE, _) => review.interaction = Interaction::Review,
                (Code::Enter, Mods::NONE, KeyEventKind::Press) => {
                    let edited = editor.text().trim().to_owned();
                    if edited.is_empty() {
                        return ReviewUpdate {
                            blocks: self.advance(false, false),
                            ..Default::default()
                        };
                    }
                    let Item::Memory(candidate, _) = review.current() else {
                        unreachable!("only a memory candidate can be edited");
                    };
                    let mut candidate = candidate.clone();
                    candidate.content = edited;
                    return review.start_save(DistillSave::Memory(candidate));
                }
                _ => editor.key(key, width),
            }
            return ReviewUpdate::default();
        }
        if key.modifiers.is_empty() {
            match key.code {
                Code::Up => review.scroll = review.scroll.saturating_sub(1),
                Code::Down => review.scroll = review.scroll.saturating_add(1),
                Code::PageUp => review.scroll = review.scroll.saturating_sub(5),
                Code::PageDown => review.scroll = review.scroll.saturating_add(5),
                Code::Home => review.scroll = 0,
                _ => {}
            }
        }
        if key.kind != KeyEventKind::Press {
            return ReviewUpdate::default();
        }
        if escape || choice == Some('q') {
            return ReviewUpdate {
                blocks: self.finish(),
                ..Default::default()
            };
        }
        match (choice, review.current()) {
            (Some('n'), _) => ReviewUpdate {
                blocks: self.advance(false, false),
                ..Default::default()
            },
            (Some('e'), Item::Memory(candidate, _)) => {
                let mut editor = Editor::default();
                editor.set(sanitize(&normalize_newlines(&candidate.content)));
                review.interaction = Interaction::Edit(editor);
                ReviewUpdate::default()
            }
            (Some('y'), Item::Memory(candidate, _)) => {
                review.start_save(DistillSave::Memory(candidate.clone()))
            }
            (Some('y'), Item::Skill(candidate)) => {
                review.start_save(DistillSave::Skill(candidate.clone()))
            }
            _ => ReviewUpdate::default(),
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(Review {
            interaction: Interaction::Edit(editor),
            ..
        }) = &mut self.active
        {
            let cursor = editor.cursor();
            editor.replace(cursor..cursor, &sanitize(&normalize_newlines(text)));
        }
    }

    /// Applies the host's completed write. The active item stays visible until this arrives.
    pub fn saved(&mut self, result: Result<Option<PathBuf>, String>) -> Vec<Block> {
        let Some(review) = &self.active else {
            return Vec::new();
        };
        let Interaction::Saving { skip_remaining } = review.interaction else {
            return Vec::new();
        };
        let mut blocks = Vec::new();
        let saved = match result {
            Ok(dir) => {
                if let Some(dir) = dir {
                    blocks.push(Block::Notice(format!(
                        "  · skill draft saved: {}\n    To install, run arbitrate skill install <dir> [--project]",
                        dir.display(),
                    )));
                }
                true
            }
            Err(error) => {
                let name = match review.current() {
                    Item::Memory(candidate, _) => &candidate.name,
                    Item::Skill(candidate) => &candidate.name,
                };
                blocks.push(Block::Error(format!(
                    "  ! {} save {name:?} failed: {error}",
                    review.label(),
                )));
                false
            }
        };
        blocks.extend(self.advance(saved, skip_remaining));
        blocks
    }

    fn advance(&mut self, saved: bool, skip_remaining: bool) -> Vec<Block> {
        let review = self.active.as_mut().expect("a review item is active");
        review.advance(saved);
        if skip_remaining || review.saved + review.dropped == review.items.len() {
            self.finish()
        } else {
            Vec::new()
        }
    }

    fn finish(&mut self) -> Vec<Block> {
        let review = self.active.take().expect("a review is active");
        let skipped = review.items.len() - review.saved - review.dropped;
        let mut blocks = vec![Block::Notice(format!(
            "  · {} distill review done: {} saved, {} dropped, {skipped} skipped",
            review.label(),
            review.saved,
            review.dropped,
        ))];
        self.active = self.pending.pop_front();
        blocks.extend(self.active.as_ref().map(Review::opened));
        blocks
    }

    pub fn lines(&self, width: u16, height: u16, theme: ThemeKind) -> Vec<Line<'static>> {
        let Some(review) = &self.active else {
            return Vec::new();
        };
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let palette = Palette::for_theme(theme);
        let (name, hint) = match review.current() {
            Item::Memory(candidate, _) => {
                (&candidate.name, "[y] save  [n] drop  [e] edit  [q] quit")
            }
            Item::Skill(candidate) => (&candidate.name, "[y] save draft  [n] drop  [q] quit"),
        };
        let hint = match review.interaction {
            Interaction::Review => hint,
            Interaction::Edit(_) => "[Enter] save  [Shift+Enter] newline  [Esc] cancel",
            Interaction::Saving {
                skip_remaining: false,
            } => "Saving…",
            Interaction::Saving {
                skip_remaining: true,
            } => "Finishing the current save…",
        };
        let height = usize::from(height);
        let mut footer = plain_lines(hint, width, palette.muted);
        footer.truncate(height);
        let budget = height - footer.len();
        let mut lines = plain_lines(
            &format!(
                "{} candidate {}/{}: {name}",
                review.label(),
                review.saved + review.dropped + 1,
                review.items.len(),
            ),
            width,
            palette.accent.add_modifier(Modifier::BOLD),
        );
        lines.truncate(budget);
        let budget = budget - lines.len();
        let mut body = match review.current() {
            Item::Memory(candidate, overlap) => {
                let mut body = plain_lines(&candidate.tagline, width, palette.text);
                if let Some(name) = overlap {
                    body.extend(plain_lines(
                        &format!("⚠ overlaps installed skill {name:?}. Saving would store this in both places."),
                        width,
                        palette.error,
                    ));
                }
                if let Interaction::Edit(editor) = &review.interaction {
                    let (edit, y) = editor_lines(editor, width, &palette);
                    let visible = edit.len().min(budget);
                    let skip = (usize::from(y) + 1).saturating_sub(visible);
                    body.truncate(budget.saturating_sub(visible));
                    body.extend(edit.into_iter().skip(skip).take(visible));
                } else {
                    body.extend(render_markdown(&sanitize(&candidate.content), width, theme));
                    if !candidate.tags.is_empty() {
                        body.extend(plain_lines(
                            &format!("tags: {}", candidate.tags.join(", ")),
                            width,
                            palette.muted,
                        ));
                    }
                }
                body
            }
            Item::Skill(candidate) => {
                let mut body = Vec::new();
                for block in skill_details(candidate) {
                    body.extend(block.lines(width, theme));
                }
                match render_skill_md(candidate) {
                    Ok(_) => body.extend(render_markdown(&sanitize(&candidate.body), width, theme)),
                    Err(error) => body.extend(render_failure(&error).lines(width, theme)),
                }
                body
            }
        };
        let scroll = if matches!(review.interaction, Interaction::Edit(_)) {
            0
        } else {
            review.scroll.min(body.len().saturating_sub(budget))
        };
        lines.extend(body.drain(scroll..).take(budget));
        lines.extend(footer);
        lines
    }
}

fn editor_lines(editor: &Editor, width: u16, palette: &Palette) -> (Vec<Line<'static>>, u16) {
    let (mut lines, x, y) = editor.layout(width);
    let mut cursor_line = Vec::new();
    let mut column = 0;
    let text = lines[usize::from(y)].to_string();
    for part in text.graphemes(true) {
        let end = column + UnicodeWidthStr::width(part);
        let mut style = palette.text;
        if (column..end).contains(&usize::from(x)) {
            style = style.add_modifier(Modifier::REVERSED);
        }
        cursor_line.push(Span::styled(part.to_owned(), style));
        column = end;
    }
    if column <= usize::from(x) {
        cursor_line.push(Span::styled(
            " ",
            palette.text.add_modifier(Modifier::REVERSED),
        ));
    }
    lines[usize::from(y)] = Line::from(cursor_line);
    (lines, y)
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn parse_args(args: &str) -> Result<bool, String> {
    let mut dry_run = false;
    for arg in args.split_whitespace() {
        if arg != "--dry-run" {
            return Err(format!(
                "/distill: unknown argument {arg:?} (usage: /distill [--dry-run])"
            ));
        }
        dry_run = true;
    }
    Ok(dry_run)
}

pub fn dry_run_report(
    gate: &GateResult,
    candidates: &[SkillCandidate],
    rejections: &[Rejection],
) -> Vec<Block> {
    if !gate.pass {
        return vec![Block::Notice(format!(
            "  · skill drafts skipped — L0 FAIL: {}. Nothing written.",
            gate.detail,
        ))];
    }
    let mut blocks: Vec<_> = rejections.iter().map(rejection_notice).collect();
    let shape = rejections.iter().filter(|r| r.stage == "shape").count();
    let evidence = rejections.iter().filter(|r| r.stage == "evidence").count();
    let l2 = rejections.iter().filter(|r| r.stage == "L2").count();
    blocks.push(Block::Notice(format!(
        "  · skill dry-run funnel: L0 PASS — {} · L1 extraction returned {} candidate(s) · drops shape {shape} / evidence {evidence} / L2 {l2} · {} passed the funnel",
        gate.detail,
        candidates.len() + rejections.len(),
        candidates.len(),
    )));
    let mut valid = 0;
    let mut grey = 0;
    for (index, candidate) in candidates.iter().enumerate() {
        blocks.push(Block::Notice(format!(
            "  · skill candidate {}/{}: {} — dry-run",
            index + 1,
            candidates.len(),
            candidate.name,
        )));
        blocks.extend(skill_details(candidate));
        match render_skill_md(candidate) {
            Ok(_) => {
                valid += 1;
                grey += usize::from(!candidate.l2_note.is_empty());
                let mut body = candidate.body.trim_end_matches('\n').lines();
                let preview = body
                    .by_ref()
                    .take(PREVIEW_LINES)
                    .collect::<Vec<_>>()
                    .join("\n");
                blocks.push(Block::Notice(preview));
                let omitted = body.count();
                if omitted > 0 {
                    blocks.push(Block::Notice(format!("    … (+{omitted} more body lines)")));
                }
            }
            Err(error) => blocks.push(render_failure(&error)),
        }
    }
    if candidates.is_empty() && rejections.is_empty() {
        blocks.push(Block::Notice(
            "  · skill distill: no reusable procedure found in this session".into(),
        ));
    }
    blocks.push(Block::Notice(format!(
        "  · dry-run done: {valid} draft(s) would be produced ({grey} grey). Nothing written."
    )));
    blocks
}

fn rejection_notice(rejection: &Rejection) -> Block {
    Block::Notice(format!(
        "  · skill candidate rejected — {} [{}]: {}",
        rejection.name, rejection.stage, rejection.reason,
    ))
}

fn skill_details(candidate: &SkillCandidate) -> Vec<Block> {
    let mut blocks = vec![Block::Notice(candidate.description.clone())];
    blocks.push(if candidate.l2_note.is_empty() {
        Block::Notice("L2: PASS".into())
    } else {
        Block::Error(format!("L2: GREY — {}", candidate.l2_note))
    });
    if !candidate.evidence.is_empty() {
        blocks.push(Block::Notice(format!(
            "Evidence from this session\n{}",
            candidate
                .evidence
                .iter()
                .flat_map(|quote| quote.lines())
                .map(|line| format!("  | {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )));
    }
    blocks
}

fn render_failure(error: &arbitrate_state::skill::SkillError) -> Block {
    Block::Error(format!("  ! Skill draft would fail to render: {error}"))
}
