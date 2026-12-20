//! Session counters and process-local timing.

use std::time::Duration;

use arbitrate_core::{pricing::format_cost, types::format_hit_ratio};

use crate::statusbar::UsageSnapshot;

#[derive(Debug, Default)]
pub struct Stats {
    pub turns: usize,
    pub tool_calls: usize,
    pub resumed: bool,
    turn_started: Option<Duration>,
    llm_started: Option<Duration>,
    first_token_seen: bool,
    first_token_sum: Duration,
    first_token_count: u32,
    llm: Duration,
    tools: Duration,
    completion: i64,
    pub last_turn_elapsed: Option<Duration>,
}

impl Stats {
    pub fn new(turns: usize, tool_calls: usize, resumed: bool) -> Self {
        Self {
            turns,
            tool_calls,
            resumed,
            ..Self::default()
        }
    }

    pub fn start_turn(&mut self, now: Duration) {
        self.turn_started = Some(now);
        self.llm_started = Some(now);
        self.first_token_seen = false;
        self.last_turn_elapsed = None;
    }

    pub fn first_token(&mut self, now: Duration) {
        if let Some(start) = self.llm_started.filter(|_| !self.first_token_seen) {
            self.first_token_seen = true;
            self.first_token_count += 1;
            self.first_token_sum += now.saturating_sub(start);
        }
    }

    pub fn end_llm(&mut self, now: Duration) {
        if let Some(start) = self.llm_started.take() {
            self.llm += now.saturating_sub(start);
        }
    }

    pub fn add_tool(&mut self, elapsed: Duration) {
        self.tools += elapsed;
    }

    pub fn stop(&mut self, now: Duration) {
        self.end_llm(now);
        if let Some(start) = self.turn_started.take() {
            self.last_turn_elapsed = Some(now.saturating_sub(start));
        }
    }

    pub fn end_turn(&mut self, now: Duration, tool_calls: usize, completion: i64) {
        self.stop(now);
        self.turns += 1;
        self.tool_calls += tool_calls;
        self.completion += completion;
    }

    pub fn footer(&self, usage: UsageSnapshot) -> String {
        let last = usage.last;
        let mut parts = vec![
            format!("{} turns", self.turns),
            format!("{} tools", self.tool_calls),
        ];
        if last.prompt_tokens != 0 {
            parts.push(format!("↑{} prompt", tokens(last.prompt_tokens)));
        }
        if last.hit_ratio() > 0.0 {
            parts.push(format!("{} cache", format_hit_ratio(&last)));
        }
        if last.completion_tokens != 0 {
            parts.push(format!("↓{}", tokens(last.completion_tokens)));
        }
        if usage.last_cost > 0.0 {
            parts.push(format_cost(usage.last_cost));
        }
        if let Some(elapsed) = self.last_turn_elapsed {
            parts.push(duration(elapsed));
        }
        format!("· {}", parts.join(" · "))
    }

    pub fn exit_summary(&self, usage: UsageSnapshot) -> Vec<String> {
        if self.turns == 0 && self.first_token_count == 0 {
            return Vec::new();
        }

        let cumulative = usage.cumulative;
        let resumed = if self.resumed { " · resumed" } else { "" };
        let mut rows = vec![format!(
            "· {} turns · {} tools · ↑{} prompt ({} cache) · ↓{} · total {} · {}{resumed}",
            self.turns,
            self.tool_calls,
            tokens(cumulative.prompt_tokens),
            format_hit_ratio(&cumulative),
            tokens(cumulative.completion_tokens),
            tokens(cumulative.total_tokens),
            format_cost(usage.cumulative_cost),
        )];
        let mut timing = Vec::new();
        if !self.llm.is_zero() {
            timing.push(format!("llm {}", duration(self.llm)));
        }
        if !self.tools.is_zero() {
            timing.push(format!("tools {}", duration(self.tools)));
        }
        if self.first_token_count != 0 {
            let seconds = self.first_token_sum.as_secs_f64() / f64::from(self.first_token_count);
            timing.push(format!("first-token avg {seconds:.1}s"));
        }
        if !self.llm.is_zero() && self.completion > 0 {
            let rate = (self.completion as f64 / self.llm.as_secs_f64()) as u64;
            timing.push(format!("{rate} tok/s"));
        }
        if !timing.is_empty() {
            rows.push(format!("· {}", timing.join(" · ")));
        }
        rows
    }
}

pub(crate) fn duration(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds >= 60 {
        format!("{}m{}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn tokens(value: i64) -> String {
    if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}
