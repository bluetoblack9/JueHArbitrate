//! Context-sensitive input hints.

use arbitrate_core::{pricing::Tier, types::Usage};

use crate::model::Mode;

const TIPS: [&str; 7] = [
    "💡 type @ to reference a file",
    "💡 type / for slash commands",
    "💡 /think <task> for deep reasoning",
    "💡 Esc interrupts a runaway response without losing history",
    "💡 ↑ recalls your previous prompt when the input is empty",
    "💡 Ctrl+R toggles reasoning visibility on assistant messages",
    "💡 Shift+Tab cycles mode: ask → plan → yolo",
];

pub fn select(mode: Mode, tier: Tier, turns: usize, usage: Usage) -> &'static str {
    if mode == Mode::Yolo {
        return "⚠ YOLO active — bash and out-of-CWD writes auto-approved";
    }
    if tier == Tier::OffPeak {
        return "🌙 off-peak — half price · type your prompt or / for commands";
    }
    if turns == 0 {
        return "Ask arbitrate anything — Enter sends · / commands · @ files · Ctrl+C quits";
    }
    if turns >= 3 {
        let ratio = usage.hit_ratio();
        if ratio >= 0.80 && usage.prompt_cache_hit_tokens > 0 {
            return "🎯 cache hot — runs are cheap · type your prompt";
        }
        if ratio < 0.30 && usage.prompt_tokens > 1_000 {
            return "💡 cache hit ratio is low — keep your prompt prefix stable";
        }
    }
    TIPS[(turns - 1) % TIPS.len()]
}
