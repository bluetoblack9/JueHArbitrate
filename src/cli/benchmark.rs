pub(super) mod workspace;

use arbitrate_agent::{Event, session::SessionRuntime};
use arbitrate_core::types::Usage;
use arbitrate_tools::cancel::CancelSignal;
use serde::Serialize;
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

pub(crate) struct Preset {
    name: &'static str,
    description: &'static str,
    target: &'static str,
    instructions: &'static str,
    build: &'static str,
    fim_min_calls: usize,
}
const PRESETS: &[Preset] = &[
    Preset {
        name: "self-hosting",
        description: "Add a cumulative cache hit ratio method to Tracker",
        target: "crates/arbitrate-core/src/cache.rs",
        instructions: "Add a public cumulative_hit_ratio method on Tracker returning self.cumulative().hit_ratio(). Keep the existing hit_ratio method intact.",
        build: "cargo test --locked -p arbitrate-core",
        fim_min_calls: 0,
    },
    Preset {
        name: "fim-patch",
        description: "Complete and apply a Rust Usage summary with FIM",
        target: "crates/arbitrate-core/src/types.rs",
        instructions: "Immediately after Usage::hit_ratio, use fim_complete to generate a method formatting Usage as e.g. prompt=100 hit=80 miss=20 ratio=80.0%. Apply its returned patch with edit.",
        build: "cargo check --locked -p arbitrate-core",
        fim_min_calls: 1,
    },
];
pub(super) fn preset(name: &str) -> Result<&'static Preset, String> {
    PRESETS.iter().find(|p| p.name == name).ok_or_else(|| {
        format!(
            "unknown benchmark task {name:?} (available: {})",
            PRESETS
                .iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}
impl Preset {
    fn prompt(&self) -> String {
        format!(
            "Read {file}. {} Modify only that file. Run `{}` and inspect the result. Finally run `git restore -- {file}` and report what happened.",
            self.instructions,
            self.build,
            file = self.target
        )
    }
}

#[derive(Default)]
struct Stats {
    turns: usize,
    calls: usize,
    fim: usize,
    ended: bool,
    errors: Vec<String>,
}
impl Stats {
    fn observe(&mut self, event: Event) {
        match event {
            Event::TurnEnd { .. } => self.turns += 1,
            Event::ToolExecStart { name, .. } => {
                self.calls += 1;
                self.fim += usize::from(name == "fim_complete");
            }
            Event::AgentEnd { .. } => self.ended = true,
            Event::ErrorEvent { err } => self.errors.push(err),
            _ => {}
        }
    }

    fn finish(&mut self, cancelled: bool, commit_failed: bool) -> Option<String> {
        let error = if cancelled {
            "benchmark cancelled"
        } else if commit_failed {
            "benchmark session commit failed"
        } else if !self.ended && self.errors.is_empty() {
            "benchmark stream closed without an end event"
        } else {
            return None;
        };
        self.errors.push(error.into());
        Some(error.into())
    }

    fn report(
        self,
        task: &Preset,
        elapsed: Duration,
        usage: Usage,
        fifth: Option<Usage>,
    ) -> Report {
        let ratio = usage.hit_ratio();
        let after = fifth.map_or(0.0, |base| {
            let hit = usage.prompt_cache_hit_tokens - base.prompt_cache_hit_tokens;
            let miss = usage.prompt_cache_miss_tokens - base.prompt_cache_miss_tokens;
            if hit + miss > 0 {
                hit as f64 / (hit + miss) as f64
            } else {
                0.0
            }
        });
        let thresholds = Thresholds {
            cache_hit_ratio_min: 0.60,
            fim_min_calls: task.fim_min_calls,
        };
        let thresholds_met =
            ratio >= thresholds.cache_hit_ratio_min && self.fim >= thresholds.fim_min_calls;
        Report {
            task: task.name,
            description: task.description,
            status: if thresholds_met && self.errors.is_empty() {
                "pass"
            } else {
                "fail"
            },
            turns: self.turns,
            elapsed: elapsed_text(elapsed),
            elapsed_sec: elapsed.as_secs_f64(),
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cache_hit_tokens: usage.prompt_cache_hit_tokens,
            cache_miss_tokens: usage.prompt_cache_miss_tokens,
            cache_hit_ratio: ratio,
            cache_hit_ratio_after_turn_5: after,
            fim_calls: self.fim,
            total_tool_calls: self.calls,
            fim_usage_ratio: if self.calls == 0 {
                0.0
            } else {
                self.fim as f64 / self.calls as f64
            },
            thresholds,
            thresholds_met,
            errors: self.errors,
        }
    }
}

#[derive(Serialize)]
struct Thresholds {
    cache_hit_ratio_min: f64,
    fim_min_calls: usize,
}

#[derive(Serialize)]
struct Report {
    task: &'static str,
    description: &'static str,
    status: &'static str,
    turns: usize,
    elapsed: String,
    elapsed_sec: f64,
    prompt_tokens: i64,
    completion_tokens: i64,
    total_tokens: i64,
    cache_hit_tokens: i64,
    cache_miss_tokens: i64,
    cache_hit_ratio: f64,
    cache_hit_ratio_after_turn_5: f64,
    fim_calls: usize,
    total_tool_calls: usize,
    fim_usage_ratio: f64,
    thresholds: Thresholds,
    thresholds_met: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
}

fn elapsed_text(duration: Duration) -> String {
    let ms = (duration.as_nanos() + 500_000) / 1_000_000;
    if ms == 0 {
        return "0s".into();
    }
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let mut text = String::new();
    if ms >= 3_600_000 {
        text.push_str(&format!("{}h", ms / 3_600_000));
    }
    if ms >= 60_000 {
        text.push_str(&format!("{}m", ms / 60_000 % 60));
    }
    text.push_str(&(ms / 1000 % 60).to_string());
    if !ms.is_multiple_of(1000) {
        text.push_str(format!(".{:03}", ms % 1000).trim_end_matches('0'));
    }
    text.push('s');
    text
}

impl Report {
    fn emit(&self, output: &str, has_fifth: bool) -> io::Result<()> {
        eprintln!(
            "benchmark: {} ({})\nstatus: {}  turns: {}  elapsed: {}",
            self.task, self.description, self.status, self.turns, self.elapsed
        );
        eprintln!(
            "prompt: {}  hit: {}  miss: {}  cache ratio: {:.1}%",
            self.prompt_tokens,
            self.cache_hit_tokens,
            self.cache_miss_tokens,
            self.cache_hit_ratio * 100.0
        );
        if has_fifth {
            eprintln!(
                "cache ratio (turn 6+): {:.1}%",
                self.cache_hit_ratio_after_turn_5 * 100.0
            );
        }
        eprintln!(
            "FIM calls: {}/{} ({:.1}%)  thresholds met: {} (cache ≥ {:.1}%, FIM ≥ {})",
            self.fim_calls,
            self.total_tool_calls,
            self.fim_usage_ratio * 100.0,
            self.thresholds_met,
            self.thresholds.cache_hit_ratio_min * 100.0,
            self.thresholds.fim_min_calls
        );
        let mut writer: Box<dyn Write> = if output.is_empty() {
            Box::new(io::stdout().lock())
        } else {
            Box::new(std::fs::File::create(output)?)
        };
        serde_json::to_writer_pretty(&mut writer, self)?;
        writer.write_all(b"\n")?;
        writer.flush()
    }
}

pub(super) async fn run(
    runtime: &SessionRuntime,
    task: &Preset,
    output: &str,
    cancel: &CancelSignal,
) -> Result<(), String> {
    let prompt = task.prompt();
    let mut stats = Stats::default();
    let started = Instant::now();
    let mut fatal = None;
    if !cancel.is_cancelled() {
        match runtime.agent.prompt(&prompt, cancel.clone()) {
            Ok(mut events) => {
                while let Some(event) = events.recv().await {
                    stats.observe(event);
                }
            }
            Err(e) => {
                stats.errors.push(e.clone());
                fatal = Some(e);
            }
        }
    }
    let elapsed = started.elapsed();
    runtime.agent.wait_idle().await;
    fatal = stats
        .finish(cancel.is_cancelled(), runtime.agent.is_commit_failed())
        .or(fatal);
    let (usage, fifth) = runtime.benchmark_usage();
    let report = stats.report(task, elapsed, usage, fifth);
    report
        .emit(output, fifth.is_some())
        .map_err(|e| format!("benchmark report: {e}"))?;
    match (fatal, report.thresholds_met) {
        (Some(error), false) => Err(format!("{error}; benchmark thresholds not met")),
        (Some(error), true) => Err(error),
        (None, false) => Err("benchmark thresholds not met".into()),
        (None, true) => Ok(()),
    }
}

#[cfg(test)]
mod tests;
