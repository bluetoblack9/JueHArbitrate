use std::path::PathBuf;

use arbitrate_agent::{
    distill::Candidate,
    memory_hook::{ObserveOutcome, ObserveResult},
    skilldistill::{GateResult, Rejection, SkillCandidate},
};
use arbitrate_state::skill::{self, SkillSet};
use arbitrate_tui::{
    distill_modal::{DistillModal, DistillSave, dry_run_report, parse_args},
    markdown::ThemeKind,
    msg::Target,
    observe::notice,
    render::Block,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn memory(name: &str) -> Candidate {
    Candidate {
        name: name.into(),
        tagline: "Keep exact session bytes".into(),
        content: "Always use append-only writes".into(),
        tags: vec!["storage".into()],
    }
}

fn procedure(name: &str) -> SkillCandidate {
    SkillCandidate {
        name: name.into(),
        description: "Confirm journal recovery".into(),
        body: "Replay the final record".into(),
        evidence: vec!["I replayed a partial journal".into()],
        ..Default::default()
    }
}

fn block_text(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|block| match block {
            Block::Notice(text) | Block::Error(text) => text.as_str(),
            other => panic!("unexpected review output {other:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn line_text(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn only_the_dry_run_argument_is_accepted() {
    assert_eq!(parse_args(""), Ok(false));
    assert_eq!(parse_args("  --dry-run  "), Ok(true));
    assert!(parse_args("--dry-run --unknown").is_err());
    assert!(parse_args("now").is_err());
}

#[test]
fn the_first_arrival_keeps_focus_until_its_review_closes() {
    for memory_first in [true, false] {
        let mut modal = DistillModal::default();
        let memory_result = Ok(vec![memory("append-only")]);
        let skill_result = Ok((vec![procedure("journal-recovery")], vec![]));
        let skills = SkillSet::new();
        let (first, second) = if memory_first {
            modal.memory_done(memory_result, &skills);
            modal.skill_done(skill_result);
            (Target::Memory, Target::Skill)
        } else {
            modal.skill_done(skill_result);
            modal.memory_done(memory_result, &skills);
            (Target::Skill, Target::Memory)
        };
        assert_eq!(modal.target(), Some(first));
        assert!(modal.key(key(KeyCode::Enter), 80).save.is_none());
        assert!(modal.key(key(KeyCode::Char('z')), 80).save.is_none());
        assert_eq!(modal.target(), Some(first));

        let skipped = modal.key(key(KeyCode::Esc), 80);
        assert!(block_text(&skipped.blocks).contains("0 saved, 0 dropped, 1 skipped"));
        assert_eq!(modal.target(), Some(second));
        modal.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), 80);
        assert_eq!(modal.target(), None);
    }
}

#[test]
fn a_failed_write_drops_that_item_and_preserves_the_remaining_review() {
    let mut modal = DistillModal::default();
    modal.memory_done(
        Ok(vec![memory("first"), memory("second"), memory("third")]),
        &SkillSet::new(),
    );
    let update = modal.key(key(KeyCode::Char('Y')), 80);
    assert!(
        matches!(update.save, Some(DistillSave::Memory(candidate)) if candidate.name == "first")
    );
    assert!(modal.saving());
    assert!(modal.key(key(KeyCode::Char('y')), 80).save.is_none());
    let blocks = modal.saved(Err("disk full".into()));
    assert!(
        matches!(blocks.as_slice(), [Block::Error(text)] if text.contains("first") && text.contains("disk full"))
    );
    assert!(!modal.saving());

    let update = modal.key(key(KeyCode::Char('y')), 80);
    assert!(
        matches!(update.save, Some(DistillSave::Memory(candidate)) if candidate.name == "second")
    );
    modal.saved(Ok(None));
    let done = modal.key(key(KeyCode::Char('q')), 80);
    assert!(block_text(&done.blocks).contains("1 saved, 1 dropped, 1 skipped"));
    assert_eq!(modal.target(), None);
}

#[test]
fn quitting_during_save_waits_for_confirmation_then_opens_the_other_review() {
    let mut modal = DistillModal::default();
    modal.memory_done(
        Ok(vec![memory("first"), memory("second")]),
        &SkillSet::new(),
    );
    modal.skill_done(Ok((vec![procedure("journal-recovery")], vec![])));

    assert!(modal.key(key(KeyCode::Char('y')), 80).save.is_some());
    let exit = modal.key(key(KeyCode::Esc), 80);
    assert!(exit.blocks.is_empty());
    assert_eq!(modal.target(), Some(Target::Memory));
    assert!(modal.saving());

    let blocks = modal.saved(Ok(None));
    assert!(block_text(&blocks).contains("1 saved, 0 dropped, 1 skipped"));
    assert_eq!(modal.target(), Some(Target::Skill));
}

#[test]
fn memory_editor_cancels_or_submits_only_the_body() {
    let mut modal = DistillModal::default();
    let mut original = memory("edit-me");
    original.content = "original".into();
    modal.memory_done(Ok(vec![original]), &SkillSet::new());
    modal.key(key(KeyCode::Char('e')), 80);
    modal.paste(" discard this");
    modal.key(key(KeyCode::Esc), 80);
    assert!(line_text(&modal.lines(80, 20, ThemeKind::Dark)).contains("original"));
    assert!(!line_text(&modal.lines(80, 20, ThemeKind::Dark)).contains("discard this"));

    modal.key(key(KeyCode::Char('e')), 80);
    modal.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), 80);
    modal.paste("  数据\r\nsecond\nthird\nfourth  ");
    let update = modal.key(key(KeyCode::Enter), 80);
    let Some(DistillSave::Memory(candidate)) = update.save else {
        panic!("Enter must save an edited memory entry");
    };
    assert_eq!(candidate.name, "edit-me");
    assert_eq!(candidate.tagline, "Keep exact session bytes");
    assert_eq!(candidate.content, "数据\nsecond\nthird\nfourth");
    assert_eq!(candidate.tags, ["storage"]);
}

#[test]
fn a_blank_memory_edit_drops_without_starting_a_write() {
    let mut modal = DistillModal::default();
    modal.memory_done(Ok(vec![memory("blank")]), &SkillSet::new());
    modal.key(key(KeyCode::Char('e')), 80);
    modal.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), 80);
    modal.paste("  ");
    let update = modal.key(key(KeyCode::Enter), 80);
    assert!(update.save.is_none());
    assert!(block_text(&update.blocks).contains("0 saved, 1 dropped"));
    assert_eq!(modal.target(), None);
}

#[test]
fn skill_acceptance_requests_a_draft_and_reports_the_manual_install_step() {
    let mut modal = DistillModal::default();
    modal.skill_done(Ok((vec![procedure("journal-recovery")], vec![])));
    modal.key(key(KeyCode::Char('e')), 80);
    modal.paste("do not edit the skill");
    let update = modal.key(key(KeyCode::Char('y')), 80);
    assert!(
        matches!(update.save, Some(DistillSave::Skill(candidate)) if candidate.body == "Replay the final record")
    );
    let blocks = modal.saved(Ok(Some(PathBuf::from("drafts/journal-recovery"))));
    let text = block_text(&blocks);
    assert!(text.contains("arbitrate skill install"));
    assert!(text.contains("drafts/journal-recovery"));
    assert!(text.contains("1 saved, 0 dropped"));
    assert_eq!(modal.target(), None);
}

#[test]
fn empty_and_failed_results_leave_the_other_review_usable() {
    let mut modal = DistillModal::default();
    let blocks = modal.memory_done(Err("timeout".into()), &SkillSet::new());
    assert!(matches!(blocks.as_slice(), [Block::Error(text)] if text.contains("timeout")));
    assert_eq!(modal.target(), None);
    modal.skill_done(Ok((vec![procedure("journal-recovery")], vec![])));
    let blocks = modal.memory_done(Ok(vec![]), &SkillSet::new());
    assert!(matches!(blocks.as_slice(), [Block::Notice(text)] if text.contains("nothing")));
    assert_eq!(modal.target(), Some(Target::Skill));
}

#[test]
fn overlap_warning_uses_the_inclusive_rejection_threshold() {
    let mut skills = SkillSet::new();
    skills.add(
        skill::parse(
            b"---\nname: exact-boundary\ndescription: zabcde\n---\n",
            "fixture",
        )
        .unwrap(),
    );
    let mut modal = DistillModal::default();
    let candidate = Candidate {
        name: String::new(),
        tagline: String::new(),
        content: "abcdef".into(),
        tags: vec![],
    };
    modal.memory_done(Ok(vec![candidate]), &skills);
    let text = line_text(&modal.lines(80, 20, ThemeKind::Dark));
    assert!(text.contains("overlaps installed skill"));
    assert!(text.contains("exact-boundary"));
    assert!(matches!(
        modal.key(key(KeyCode::Char('y')), 80).save,
        Some(DistillSave::Memory(_))
    ));
}

#[test]
fn review_wraps_unicode_with_visible_action_keys_and_scrolling() {
    let mut modal = DistillModal::default();
    let mut candidate = procedure("journal-recovery");
    candidate.evidence = vec!["日本語中文证据".into()];
    candidate.body = (0..20).map(|n| format!("第 {n} 步\n")).collect();
    candidate.l2_note = "similarity 0.48".into();
    modal.skill_done(Ok((vec![candidate], vec![])));
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        for width in [40, 80, 120] {
            let lines = modal.lines(width, 8, theme);
            assert!(lines.len() <= 8);
            assert!(lines.iter().all(|line| line.width() <= width as usize));
            let text = line_text(&lines);
            assert!(text.contains("日本語中文证据"), "{text}");
            assert!(text.contains("L2: GREY"), "{text}");
            assert!(text.contains("[y] save draft"), "{text}");
        }
    }
    modal.key(key(KeyCode::PageDown), 40);
    let text = line_text(&modal.lines(40, 8, ThemeKind::Dark));
    assert!(text.contains("第 "), "{text}");
    assert!(text.contains("[y] save draft"), "{text}");
}

#[test]
fn dry_run_lists_funnel_drops_and_only_valid_truncated_body_previews() {
    let gate = GateResult {
        pass: true,
        boost: false,
        detail: "42 messages / 17 tool calls".into(),
    };
    let mut valid = procedure("valid-procedure");
    valid.body = (1..=30).map(|n| format!("body line {n:02}\n")).collect();
    valid.l2_note = "similarity 0.48".into();
    let mut invalid = procedure("INVALID");
    invalid.body = "invalid body must stay hidden".into();
    let rejected = ["shape", "evidence", "L2"].map(|stage| Rejection {
        name: "rejected-procedure".into(),
        reason: format!("rejected by {stage}"),
        stage,
    });
    let blocks = dry_run_report(&gate, &[valid, invalid], &rejected);
    let text = block_text(&blocks);
    for expected in [
        "L0 PASS",
        "42 messages / 17 tool calls",
        "L1 extraction returned 5 candidate(s)",
        "shape 1 / evidence 1 / L2 1",
        "rejected by evidence",
        "L2: GREY",
        "L2: PASS",
        "I replayed a partial journal",
        "body line 01",
        "body line 20",
        "+10 more body lines",
        "would fail to render",
        "1 draft(s) would be produced",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text:?}");
    }
    assert!(!text.contains("body line 21"));
    assert!(!text.contains("invalid body must stay hidden"));
    assert!(
        blocks.iter().any(
            |block| matches!(block, Block::Error(text) if text.contains("would fail to render"))
        )
    );
}

#[test]
fn only_committed_observations_are_reported_as_saved() {
    let result = |outcome| ObserveResult {
        name: "append-only".into(),
        tagline: "Keep exact session bytes".into(),
        outcome,
    };
    assert!(
        matches!(notice(result(ObserveOutcome::Saved)), Block::Notice(text) if text.contains("saved to M") && text.contains("Keep exact session bytes"))
    );
    assert!(
        matches!(notice(result(ObserveOutcome::Confirmed)), Block::Error(text) if text.contains("append-only") && text.contains("already confirmed") && text.contains("memory_remember") && !text.contains("saved to M"))
    );
    assert!(
        matches!(notice(result(ObserveOutcome::WriteError("disk full".into()))), Block::Error(text) if text.contains("disk full") && !text.contains("saved to M"))
    );
}
