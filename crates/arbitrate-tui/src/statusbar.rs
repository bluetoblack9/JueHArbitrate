//! Single-row status bar and read-only accounting snapshot.

use std::time::Duration;

use arbitrate_core::{
    budget::{self, Severity},
    cache::Tracker,
    pricing::{self, Tier},
    types::{Usage, format_hit_ratio},
};
use arbitrate_tools::tools::plan::Status as StepStatus;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{
    agent_stream::Stream,
    markdown::{MarkdownPalette, ThemeKind},
    model::Mode,
    summary::duration,
};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageSnapshot {
    pub cumulative: Usage,
    pub last: Usage,
    pub cumulative_cost: f64,
    pub last_cost: f64,
}

impl From<&Tracker> for UsageSnapshot {
    fn from(tracker: &Tracker) -> Self {
        Self {
            cumulative: tracker.cumulative(),
            last: tracker.last(),
            cumulative_cost: tracker.cumulative_cost(),
            last_cost: tracker.last_cost(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub model: String,
    pub mode: Mode,
    pub goal: Option<String>,
    pub effort: String,
    pub upgrade: Option<String>,
    pub agents: usize,
    pub bg_done: usize,
    pub cron: Option<String>,
    pub unix_seconds: i64,
}

const PIN: u8 = 0;
const HIGH: u8 = 1;
const MEDIUM: u8 = 2;
const LOW: u8 = 3;

type Segment = (Span<'static>, u8);

impl Status {
    pub(crate) fn set_goal_turns(&mut self, turns: Option<(usize, usize)>) {
        self.goal = turns.map(|(completed, maximum)| format!("🎯 goal {completed}/{maximum}"));
    }

    pub fn render(
        &self,
        width: u16,
        theme: ThemeKind,
        usage: UsageSnapshot,
        stream: &Stream,
        now: Duration,
    ) -> Line<'static> {
        if width == 0 {
            return Line::default();
        }
        let palette = MarkdownPalette::for_theme(theme);
        let mute = palette.quote_bar;
        let normal = palette.text;
        let (ok, warn, critical) = match theme {
            ThemeKind::Dark => (Color::LightGreen, Color::LightYellow, Color::LightRed),
            ThemeKind::Light => (Color::Green, Color::Rgb(145, 87, 0), Color::Red),
        };
        let badge = |color| normal.fg(color).bold();
        let mut left = vec![
            segment("arbitrate", mute, LOW),
            segment(&self.model, normal, PIN),
        ];
        let mode = match self.mode {
            Mode::Ask => None,
            Mode::Yolo => Some(("YOLO".into(), critical)),
            Mode::Analyze => Some(("PLAN:ANALYZE".into(), ok)),
            Mode::Execute => {
                let total = stream.plan_steps.len();
                let done = stream
                    .plan_steps
                    .iter()
                    .filter(|step| {
                        matches!(step.status, StepStatus::Completed | StepStatus::Skipped)
                    })
                    .count();
                let label = if total == 0 {
                    "PLAN:EXEC".into()
                } else {
                    format!("PLAN:EXEC {done}/{total}")
                };
                Some((label, warn))
            }
        };
        if let Some((label, color)) = mode {
            left.push(segment(label, badge(color), PIN));
        }
        if let Some(goal) = self.goal.as_ref() {
            left.push(segment(goal, badge(warn), HIGH));
        }
        match self.effort.as_str() {
            "high" => left.push(segment("effort:high", mute, LOW)),
            "max" => left.push(segment("effort:max", badge(warn), LOW)),
            _ => {}
        }
        if let Some(start) = stream.started {
            left.push(segment(
                stream_label(now.saturating_sub(start), stream.bytes),
                mute,
                PIN,
            ));
        }
        if let Some(upgrade) = self.upgrade.as_ref() {
            left.push(segment(format!("new {upgrade}"), normal.fg(ok), LOW));
        }

        let used = usage.last.prompt_tokens;
        let percent = (budget::fraction(&self.model, used) * 100.0) as i64;
        let budget_label = format!("ctx {percent}%");
        let budget_segment = match budget::classify(&self.model, used) {
            Severity::Ok => segment(budget_label, mute, LOW),
            Severity::Warn => segment(format!("! {budget_label}"), normal.fg(warn), HIGH),
            Severity::Critical => segment(
                format!("! {budget_label} — /compact soon"),
                badge(critical),
                PIN,
            ),
        };
        let cache_style = if usage.cumulative.hit_ratio() >= 0.80 {
            normal.fg(ok)
        } else {
            normal
        };
        let mut right = vec![
            segment(
                format!("cache {}", format_hit_ratio(&usage.cumulative)),
                cache_style,
                MEDIUM,
            ),
            segment(
                format!("cost {}", pricing::format_cost(usage.cumulative_cost)),
                normal,
                MEDIUM,
            ),
            budget_segment,
            segment(tier_label(self.unix_seconds), mute, LOW),
        ];
        if self.agents > 0 {
            right.push(segment(
                format!("agents {}", self.agents),
                normal.fg(ok),
                MEDIUM,
            ));
        }
        if self.bg_done > 0 {
            right.push(segment(
                format!("bg done {}", self.bg_done),
                normal.fg(warn),
                MEDIUM,
            ));
        }
        if let Some(cron) = self.cron.as_ref() {
            right.push(segment(cron, normal.fg(ok), LOW));
        }

        left.retain(|(span, _)| !span.content.is_empty());
        right.retain(|(span, _)| !span.content.is_empty());
        let available = usize::from(width).saturating_sub(2).max(1);
        for priority in [LOW, MEDIUM, HIGH] {
            while total_width(&left, &right) > available {
                if let Some(index) = right.iter().rposition(|entry| entry.1 == priority) {
                    right.remove(index);
                } else if let Some(index) = left.iter().rposition(|entry| entry.1 == priority) {
                    left.remove(index);
                } else {
                    break;
                }
            }
        }

        let mut spans = join(left);
        let gap = available.saturating_sub(total_width_spans(&spans) + segments_width(&right));
        if !right.is_empty() {
            spans.push(Span::raw(" ".repeat(gap.max(if spans.is_empty() {
                0
            } else {
                2
            }))));
            spans.extend(join(right));
        }
        Line::from(clip_spans(spans, available))
    }
}

fn segment(text: impl Into<String>, style: Style, priority: u8) -> Segment {
    let text = crate::render::sanitize(&text.into()).replace('\n', " ");
    (Span::styled(text, style), priority)
}

fn total_width(left: &[Segment], right: &[Segment]) -> usize {
    segments_width(left)
        + segments_width(right)
        + if left.is_empty() || right.is_empty() {
            0
        } else {
            2
        }
}

fn segments_width(segments: &[Segment]) -> usize {
    segments.iter().map(|(span, _)| span.width()).sum::<usize>()
        + 2 * segments.len().saturating_sub(1)
}

fn total_width_spans(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

fn join(segments: Vec<Segment>) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (span, _) in segments {
        if !spans.is_empty() {
            spans.push(Span::raw("  "));
        }
        spans.push(span);
    }
    spans
}

pub(crate) fn clip_spans(spans: Vec<Span<'static>>, mut remaining: usize) -> Vec<Span<'static>> {
    let mut clipped = Vec::new();
    for span in spans {
        let mut end = 0;
        for grapheme in span.content.graphemes(true) {
            let width = grapheme.width();
            if width > remaining {
                clipped.push(Span::styled(span.content[..end].to_owned(), span.style));
                return clipped;
            }
            remaining -= width;
            end += grapheme.len();
        }
        clipped.push(span);
    }
    clipped
}

fn stream_label(elapsed: Duration, bytes: usize) -> String {
    if elapsed < Duration::from_secs(1) {
        return "● streaming".into();
    }
    let mut label = format!("● {}", duration(elapsed));
    if bytes != 0 {
        let tokens = bytes / 4;
        let estimate = if tokens >= 1_000 {
            format!("{:.1}k", tokens as f64 / 1_000.0)
        } else {
            tokens.to_string()
        };
        label.push_str(&format!(" · ↓~{estimate}tok"));
    }
    label
}

fn tier_label(now: i64) -> String {
    let tier = pricing::current_tier(now);
    let label = pricing::tier_label(tier);
    let (next, transition) = pricing::next_transition(now);
    if tier != Tier::Standard || next != Tier::OffPeak || transition <= now {
        return label.into();
    }
    let minutes = (transition - now) / 60;
    let countdown = if minutes == 0 {
        "<1m".into()
    } else if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h{}m", minutes / 60, minutes % 60)
    };
    format!("{label} (off-peak in {countdown})")
}
