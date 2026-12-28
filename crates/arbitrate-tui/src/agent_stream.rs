//! Event-driven assistant and tool output.

use std::time::Duration;

use arbitrate_agent::Event;
use arbitrate_core::{
    i18n::{self, Arg},
    types::Message,
};
use arbitrate_tools::tools::plan::{Status as StepStatus, Step};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{
    markdown::ThemeKind,
    model::Mode,
    render::{Block, plain_lines, render_reasoning, sanitize, tool_label},
    statusbar::{UsageSnapshot, clip_spans},
    styles::Palette,
    summary::{Stats, duration},
    terminal::{LiveStreamChunker, active_open_fence},
};

#[derive(Clone, Copy)]
pub struct StreamView {
    pub width: u16,
    pub height: u16,
    pub show_reasoning: bool,
    pub theme: ThemeKind,
}

impl StreamView {
    fn threshold(self) -> usize {
        usize::from(self.height.saturating_sub(10).max(4))
    }

    fn reasoning_rows(self) -> usize {
        self.threshold().saturating_sub(4).max(3)
    }
}

#[derive(Default)]
struct Segment {
    body: LiveStreamChunker,
    reasoning: String,
}

struct Tool {
    call_id: String,
    name: String,
    args: String,
    started: Duration,
    segment: Segment,
    done: Option<bool>,
}

pub struct Stream {
    pub stats: Stats,
    pub plan_steps: Vec<Step>,
    pub plan_current: isize,
    pub(crate) batch_approval: Option<bool>,
    pub bytes: usize,
    pub started: Option<Duration>,
    pub failed: bool,
    pub last_message: Option<Message>,
    pub(crate) goal_work: arbitrate_agent::goal::TurnResult,
    assistant: Segment,
    tools: Vec<Tool>,
    footer_committed: bool,
}

impl Default for Stream {
    fn default() -> Self {
        Self {
            stats: Stats::default(),
            plan_steps: Vec::new(),
            plan_current: -1,
            batch_approval: None,
            bytes: 0,
            started: None,
            failed: false,
            last_message: None,
            goal_work: Default::default(),
            assistant: Segment::default(),
            tools: Vec::new(),
            footer_committed: false,
        }
    }
}

impl Stream {
    pub fn start(&mut self, now: Duration) {
        self.started = Some(now);
        self.batch_approval = None;
        self.bytes = 0;
        self.failed = false;
        self.last_message = None;
        self.goal_work = Default::default();
        self.assistant = Segment::default();
        self.tools.clear();
        self.footer_committed = false;
    }

    pub fn close(&mut self, now: Duration, view: StreamView) -> Vec<Block> {
        self.stats.stop(now);
        self.started = None;
        let mut blocks = self.finish_assistant(None, view.show_reasoning);
        for mut tool in self.tools.drain(..).filter(|tool| tool.done.is_none()) {
            self.stats.add_tool(now.saturating_sub(tool.started));
            if let Some(tail) = tool.segment.body.finish(|text| {
                vec![Block::ToolChunk {
                    name: tool.name.clone(),
                    text: text.to_owned(),
                }]
            }) {
                blocks.extend(tail);
            }
        }
        blocks
    }

    pub fn event(
        &mut self,
        event: Event,
        now: Duration,
        view: StreamView,
        mode: &mut Mode,
        usage: UsageSnapshot,
    ) -> Vec<Block> {
        match event {
            Event::AgentStart => {}
            Event::TurnStart { .. } => self.stats.start_turn(now),
            Event::MessageStart { message } if message.role == "assistant" => {
                self.assistant = Segment::default();
            }
            Event::MessageDelta { delta, reasoning } => {
                if !delta.is_empty() {
                    self.stats.first_token(now);
                    self.bytes = self.bytes.saturating_add(delta.len());
                }
                let continued = self.assistant.body.is_chunked();
                return self
                    .assistant
                    .push(&delta, reasoning, view, |text| Block::Assistant {
                        text,
                        reasoning: String::new(),
                        continued,
                    });
            }
            Event::MessageEnd { message } if message.role == "assistant" => {
                self.stats.end_llm(now);
                let blocks = self.finish_assistant(Some(&message), view.show_reasoning);
                if !message.content.is_empty() {
                    self.goal_work.text.clone_from(&message.content);
                }
                self.last_message = Some(message);
                return blocks;
            }
            Event::MessageStart { .. } | Event::MessageEnd { .. } => {}
            Event::ToolExecStart {
                call_id,
                name,
                args,
            } => {
                self.tools.push(Tool {
                    call_id,
                    name,
                    args,
                    started: now,
                    segment: Segment::default(),
                    done: None,
                });
            }
            Event::ToolDelta {
                call_id,
                delta,
                reasoning,
                ..
            } => {
                if let Some(tool) = self
                    .tools
                    .iter_mut()
                    .find(|tool| tool.call_id == call_id && tool.done.is_none())
                {
                    return tool
                        .segment
                        .push(&delta, reasoning, view, |text| Block::ToolChunk {
                            name: tool.name.clone(),
                            text,
                        });
                }
            }
            Event::ToolExecEnd {
                call_id,
                name,
                mut args,
                mut result,
                err,
            } => {
                let tokens = completion_tokens(&result);
                let mut streamed_bytes = 0;
                let mut elapsed = None;
                let mut blocks = Vec::new();
                if let Some(tool) = self
                    .tools
                    .iter_mut()
                    .rev()
                    .find(|tool| tool.call_id == call_id)
                {
                    if tool.done.is_some() {
                        return Vec::new();
                    }
                    tool.done = Some(err.is_some());
                    let time = now.saturating_sub(tool.started);
                    self.stats.add_tool(time);
                    elapsed = (time >= Duration::from_millis(100)).then_some(time);
                    if args.is_empty() {
                        args.clone_from(&tool.args);
                    }
                    let mut segment = std::mem::take(&mut tool.segment);
                    if segment.body.is_chunked() {
                        let streamed = segment.body.full_text();
                        if let Some(offset) = result.rfind(streamed) {
                            streamed_bytes = streamed.len();
                            result.replace_range(offset..offset + streamed.len(), "");
                        }
                        if let Some(tail) = segment.body.finish(|text| {
                            vec![Block::ToolChunk {
                                name: name.clone(),
                                text: text.to_owned(),
                            }]
                        }) {
                            blocks.extend(tail);
                        }
                    }
                }
                blocks.push(Block::Tool {
                    streamed_bytes,
                    name,
                    args,
                    result,
                    error: err,
                    elapsed,
                    tokens,
                });
                return blocks;
            }
            Event::TurnEnd {
                tool_calls, usage, ..
            } => {
                self.goal_work.tool_calls = self.goal_work.tool_calls.saturating_add(tool_calls);
                self.goal_work.tokens = self.goal_work.tokens.saturating_add(usage.total_tokens);
                self.stats
                    .end_turn(now, tool_calls, usage.completion_tokens);
            }
            Event::AgentEnd { .. } => {
                self.stats.stop(now);
                if !self.footer_committed {
                    self.footer_committed = true;
                    let mut blocks = self.finish_assistant(None, view.show_reasoning);
                    blocks.push(Block::Notice(self.stats.footer(usage)));
                    return blocks;
                }
            }
            Event::ErrorEvent { err } => {
                self.stats.stop(now);
                self.failed = true;
                let mut blocks = self.finish_assistant(None, view.show_reasoning);
                blocks.push(Block::Error(format!("! error: {err}")));
                return blocks;
            }
            Event::PlanProposalApproved { steps } => {
                *mode = Mode::Execute;
                self.plan_steps = steps
                    .into_iter()
                    .map(|text| Step {
                        text,
                        status: StepStatus::Pending,
                    })
                    .collect();
                self.plan_current = -1;
                let label = match self.batch_approval.take() {
                    Some(true) => "▸ plan approved — auto-approve per active step",
                    Some(false) => "▸ plan approved — ask per call",
                    None => "▸ plan approved",
                };
                return vec![Block::Notice(label.into())];
            }
            Event::PlanProposalAdjustRequested { feedback } => {
                self.batch_approval = None;
                *mode = Mode::Analyze;
                let mut notice = "▸ plan rejected — re-thinking".to_owned();
                if !feedback.is_empty() {
                    notice.push_str(&format!(" (feedback: {})", one_line(&feedback, 60)));
                }
                return vec![Block::Notice(notice)];
            }
            Event::PlanProposalCancelled => {
                self.batch_approval = None;
                *mode = Mode::Ask;
                self.plan_steps.clear();
                self.plan_current = -1;
                return vec![Block::Notice("▸ plan cancelled — exited /plan mode".into())];
            }
            Event::PlanStepUpdated { steps, current_idx } => {
                self.plan_steps = steps;
                self.plan_current = current_idx;
            }
        }
        Vec::new()
    }

    fn finish_assistant(&mut self, message: Option<&Message>, show_reasoning: bool) -> Vec<Block> {
        let Segment {
            mut body,
            mut reasoning,
        } = std::mem::take(&mut self.assistant);
        if let Some(message) = message {
            if !message.reasoning_content.is_empty() {
                reasoning.clone_from(&message.reasoning_content);
            }
            if body.full_text().is_empty() && !message.content.is_empty() {
                return vec![Block::Assistant {
                    text: message.content.clone(),
                    reasoning: if show_reasoning {
                        reasoning
                    } else {
                        String::new()
                    },
                    continued: false,
                }];
            }
        }
        if !show_reasoning {
            reasoning.clear();
        }
        let continued = body.is_chunked();
        if let Some(blocks) = body.finish(|text| {
            vec![Block::Assistant {
                text: text.to_owned(),
                reasoning: reasoning.clone(),
                continued,
            }]
        }) {
            return blocks;
        }
        if continued && !reasoning.is_empty() {
            return vec![Block::Assistant {
                text: String::new(),
                reasoning,
                continued,
            }];
        }
        Vec::new()
    }

    pub fn preview(&self, now: Duration, view: StreamView) -> Vec<Line<'static>> {
        let Some(start) = self.started else {
            return Vec::new();
        };
        if view.width == 0 || view.height == 0 {
            return Vec::new();
        }
        let elapsed = now.saturating_sub(start);
        let spinner = ["◐", "◓", "◑", "◒"][(elapsed.as_millis() / 120 % 4) as usize];
        let elapsed_label = if elapsed.as_secs() > 0 {
            format!(" {}", duration(elapsed))
        } else {
            String::new()
        };
        let palette = Palette::for_theme(view.theme);
        let mut lines = Vec::new();
        if !self.failed
            && self.tools.is_empty()
            && self.assistant.body.live_text().is_empty()
            && self.assistant.reasoning.is_empty()
        {
            let seconds = elapsed.as_secs() as i64;
            let label = match seconds {
                0 => i18n::t("view.thinking", &[]),
                1..60 => i18n::t("view.thinking_s", &[Arg::Int(seconds)]),
                _ => i18n::t(
                    "view.thinking_ms",
                    &[Arg::Int(seconds / 60), Arg::Int(seconds % 60)],
                ),
            };
            lines.push(crate::render::truncate_line(
                &format!("{spinner} {label}"),
                view.width,
                palette.muted,
            ));
        }
        let mut activity = Vec::new();
        let mut done = 0;
        let mut failed = 0;
        for tool in &self.tools {
            match tool.done {
                Some(true) => failed += 1,
                Some(false) => done += 1,
                None => {
                    let elapsed = now.saturating_sub(tool.started);
                    let elapsed_label = if elapsed.as_secs() > 0 {
                        format!(" · {}", duration(elapsed))
                    } else {
                        String::new()
                    };
                    let label = tool_label(&tool.name, &tool.args);
                    let label = label.trim().trim_start_matches("↳ ");
                    let style = if tool.name == "Skill" {
                        palette.accent.bold()
                    } else {
                        palette.tool
                    };
                    activity.push(Span::styled(
                        sanitize(&format!("{spinner} {label} …{elapsed_label}")).replace('\n', " "),
                        style,
                    ));
                    tool.segment
                        .preview(view, spinner, &elapsed_label, None, &mut lines);
                }
            }
        }
        self.assistant.preview(
            view,
            spinner,
            &elapsed_label,
            Some(if self.assistant.body.is_chunked() {
                "▸ arbitrate (续)"
            } else {
                "▸ arbitrate"
            }),
            &mut lines,
        );
        if done != 0 {
            activity.push(Span::styled(format!("✓ {done} done"), palette.muted));
        }
        if failed != 0 {
            activity.push(Span::styled(format!("! {failed} failed"), palette.error));
        }
        lines.drain(..lines.len().saturating_sub(view.threshold()));
        if !activity.is_empty() {
            let mut spans = Vec::new();
            for label in activity {
                if !spans.is_empty() {
                    spans.push(Span::raw(" · "));
                }
                spans.push(label);
            }
            lines.insert(0, Line::from(clip_spans(spans, usize::from(view.width))));
        }
        lines
    }
}

impl Segment {
    fn push(
        &mut self,
        delta: &str,
        reasoning: bool,
        view: StreamView,
        block: impl Fn(String) -> Block,
    ) -> Vec<Block> {
        if reasoning {
            self.reasoning.push_str(delta);
            return Vec::new();
        }
        let measure = |text: &str| {
            if view.width == 0 || view.height == 0 {
                return 0;
            }
            let thinking = if self.reasoning.is_empty() {
                0
            } else if view.show_reasoning {
                let rows = wrapped_rows(&self.reasoning, view.width.saturating_sub(2));
                1 + rows.min(view.reasoning_rows())
            } else {
                1
            };
            1 + thinking + wrapped_rows(text, view.width.saturating_sub(2))
        };
        self.body
            .push_measured(
                delta,
                view.threshold(),
                measure,
                |text| vec![block(text.to_owned())],
                stream_fence_open,
            )
            .unwrap_or_default()
    }

    fn preview(
        &self,
        view: StreamView,
        spinner: &str,
        elapsed: &str,
        label: Option<&str>,
        lines: &mut Vec<Line<'static>>,
    ) {
        let palette = Palette::for_theme(view.theme);
        if !self.body.live_text().is_empty() {
            if let Some(label) = label {
                lines.extend(plain_lines(label, view.width, palette.accent));
            }
            let indent = if view.width > 2 { 2 } else { 0 };
            let mut body = plain_lines(self.body.live_text(), view.width - indent, palette.text);
            if indent != 0 {
                for line in &mut body {
                    line.spans.insert(0, Span::raw("  "));
                }
            }
            lines.extend(body);
        }
        if self.reasoning.is_empty() {
            return;
        }
        if view.show_reasoning {
            lines.extend(render_reasoning(
                &self.reasoning,
                view.width,
                view.theme,
                Some(view.threshold()),
            ));
        } else {
            lines.push(crate::render::truncate_line(
                &format!("{spinner} ▸ reasoning…{elapsed} (Ctrl+R to toggle)"),
                view.width,
                palette.reasoning,
            ));
        }
    }
}

fn stream_fence_open(text: &str) -> bool {
    if active_open_fence(text).is_some() {
        return true;
    }
    // Without a newline, a later delta can turn an apparent closing fence into code.
    !text.ends_with('\n')
        && text
            .rsplit_once('\n')
            .is_some_and(|(complete, _)| active_open_fence(complete).is_some())
}

fn wrapped_rows(text: &str, width: u16) -> usize {
    if text.is_empty() {
        return 0;
    }
    let width = usize::from(width.max(1));
    text.split('\n')
        .map(|line| {
            let mut rows = 1;
            let mut used = 0;
            for grapheme in line.graphemes(true) {
                let size = grapheme.width().min(width);
                if used + size > width {
                    rows += 1;
                    used = 0;
                }
                used += size;
            }
            rows
        })
        .sum()
}

fn one_line(text: &str, width: usize) -> String {
    let text = sanitize(text);
    let mut remaining = width;
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .graphemes(true)
        .take_while(|part| {
            let size = part.width();
            if size > remaining {
                return false;
            }
            remaining -= size;
            true
        })
        .collect()
}

fn completion_tokens(result: &str) -> Option<u64> {
    result
        .match_indices("completion ")
        .find_map(|(start, label)| {
            let tail = &result[start + label.len()..];
            let end = tail
                .find(|ch: char| !ch.is_ascii_digit())
                .unwrap_or(tail.len());
            tail[..end].parse::<u64>().ok().filter(|count| *count > 0)
        })
}
