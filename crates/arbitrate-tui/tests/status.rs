use std::time::Duration;

use arbitrate_core::{pricing::Tier, types::Usage};
use arbitrate_tui::{
    agent_stream::Stream,
    markdown::ThemeKind,
    model::Mode,
    placeholder::select,
    statusbar::{Status, UsageSnapshot},
    summary::Stats,
};

#[test]
fn yolo_placeholder_precedes_off_peak_and_cache() {
    let usage = Usage {
        prompt_tokens: 1_100,
        prompt_cache_hit_tokens: 880,
        prompt_cache_miss_tokens: 220,
        ..Usage::default()
    };
    assert!(select(Mode::Yolo, Tier::OffPeak, 3, usage).contains("YOLO"));
    assert!(select(Mode::Ask, Tier::OffPeak, 3, usage).contains("off-peak"));
    assert!(select(Mode::Ask, Tier::Standard, 3, usage).contains("cache hot"));
}

#[test]
fn throughput_excludes_tools_and_resumed_completion() {
    let mut stats = Stats::new(4, 20, true);
    stats.start_turn(Duration::ZERO);
    stats.first_token(Duration::from_millis(500));
    stats.end_llm(Duration::from_secs(2));
    stats.add_tool(Duration::from_secs(8));
    stats.end_turn(Duration::from_secs(10), 2, 100);
    let lines = stats.exit_summary(UsageSnapshot {
        cumulative: Usage {
            completion_tokens: 1_000,
            ..Usage::default()
        },
        ..UsageSnapshot::default()
    });
    assert!(lines[0].contains("5 turns · 22 tools"));
    assert!(lines[0].ends_with("resumed"));
    assert_eq!(
        lines[1],
        "· llm 2s · tools 8s · first-token avg 0.5s · 50 tok/s"
    );
}

#[test]
fn status_uses_recent_prompt_and_stays_on_one_line_when_narrowed() {
    let status = Status {
        model: "deepseek-v4.1-flash".into(),
        ..Status::default()
    };
    let usage = UsageSnapshot {
        last: Usage {
            prompt_tokens: 750_000,
            completion_tokens: 500_000,
            ..Usage::default()
        },
        ..UsageSnapshot::default()
    };
    let stream = Stream::default();
    let render = |width| status.render(width, ThemeKind::Dark, usage, &stream, Duration::ZERO);
    for width in 0..=160 {
        let line = render(width);
        assert!(line.width() <= usize::from(width));
    }
    assert!(render(160).to_string().contains("ctx 75% — /compact soon"));
}

#[test]
fn accounting_is_read_only_and_compaction_only_resets_recent_context() {
    use arbitrate_core::cache::Tracker;
    let tracker = Tracker::new();
    tracker.set_base_locked(
        Usage {
            total_tokens: 30000,
            ..Default::default()
        },
        2.0,
    );
    tracker.record(
        Usage {
            prompt_tokens: 600_000,
            prompt_cache_hit_tokens: 480_000,
            prompt_cache_miss_tokens: 120_000,
            completion_tokens: 200000,
            total_tokens: 800000,
        },
        "deepseek-flash",
        Tier::Standard,
    );
    let before = UsageSnapshot::from(&tracker);
    let status = Status {
        model: "deepseek-flash".into(),
        ..Default::default()
    };
    let stream = Stream::default();
    let render = |s: &Status| {
        s.render(
            200,
            ThemeKind::Light,
            UsageSnapshot::from(&tracker),
            &stream,
            Duration::ZERO,
        )
        .to_string()
    };
    let text = render(&status);
    assert!(text.contains("! ctx 60%") && !text.contains("/compact"));
    assert!(text.contains("cache 80.0%"));
    assert!(
        render(&Status {
            model: "gpt-4o".into(),
            unix_seconds: 50000,
            ..Default::default()
        })
        .contains("/compact soon")
    );
    assert_eq!(UsageSnapshot::from(&tracker), before);
    tracker.seal();
    assert!(render(&status).contains("ctx 0%"));
    assert_eq!(tracker.cumulative(), before.cumulative);
    assert_eq!(tracker.cumulative_cost(), before.cumulative_cost);
}
#[test]
fn crossing_a_minute_preserves_the_stream_estimate_and_completed_plan_count() {
    use arbitrate_tools::tools::plan::{Status as StepStatus, Step};
    let mut stream = Stream::default();
    stream.start(Duration::ZERO);
    stream.bytes = 4040;
    for status in [
        StepStatus::Completed,
        StepStatus::Skipped,
        StepStatus::Pending,
    ] {
        stream.plan_steps.push(Step {
            status,
            text: "step".into(),
        })
    }
    let status = Status {
        model: "模型".into(),
        mode: Mode::Execute,
        goal: Some("G".into()),
        effort: "max".into(),
        agents: 2,
        bg_done: 1,
        cron: Some("cron 1".into()),
        upgrade: Some("v2".into()),
        ..Default::default()
    };
    for (seconds, expected) in [(59, "59s"), (60, "1m0s")] {
        let text = status
            .render(
                240,
                ThemeKind::Dark,
                Default::default(),
                &stream,
                Duration::from_secs(seconds),
            )
            .to_string();
        for fragment in [
            "PLAN:EXEC 2/3",
            expected,
            "↓~1.0ktok",
            "agents 2",
            "bg done 1",
            "cron 1",
            "new v2",
        ] {
            assert!(text.contains(fragment), "{text} missing {fragment}")
        }
    }
}
#[test]
fn placeholder_thresholds_are_strict_on_low_hits_and_turn_count() {
    let hint = |turns, total, hit| {
        select(
            Mode::Ask,
            Tier::Standard,
            turns,
            Usage {
                prompt_tokens: total,
                prompt_cache_hit_tokens: hit,
                prompt_cache_miss_tokens: 100 - hit,
                ..Default::default()
            },
        )
    };
    assert!(!hint(2, 2000, 90).contains("cache hot"));
    assert!(!hint(3, 1000, 29).contains("low"));
    assert!(!hint(3, 1001, 30).contains("low"));
    assert!(hint(3, 1001, 29).contains("low"));
    assert_eq!(hint(1, 1001, 50), hint(8, 1001, 50));
}

#[test]
fn resumed_accounting_uses_k_for_million_token_totals_and_omits_timing() {
    let stats = Stats::new(4, 20, true);
    let usage = UsageSnapshot {
        cumulative: Usage {
            prompt_tokens: 1_200_000,
            prompt_cache_hit_tokens: 960_000,
            prompt_cache_miss_tokens: 240_000,
            completion_tokens: 456_000,
            total_tokens: 1_656_000,
        },
        cumulative_cost: 0.42,
        last: Usage {
            prompt_tokens: 1_200_000,
            ..Usage::default()
        },
        ..UsageSnapshot::default()
    };
    assert_eq!(
        stats.exit_summary(usage),
        [
            "· 4 turns · 20 tools · ↑1200.0k prompt (80.0% cache) · ↓456.0k · total 1656.0k · $0.420 · resumed"
        ]
    );
    assert!(stats.footer(usage).contains("↑1200.0k prompt"));
}

#[test]
fn narrowing_drops_lower_priority_and_rightmost_badges_first() {
    let status = Status {
        model: "模型".into(),
        mode: Mode::Yolo,
        goal: Some("G".into()),
        effort: "high".into(),
        upgrade: Some("v2".into()),
        agents: 2,
        bg_done: 1,
        cron: Some("cron".into()),
        ..Default::default()
    };
    let stream = Stream::default();
    let minimum_width = |fragment: &str| {
        (12..=200)
            .find(|&width| {
                let line = status.render(
                    width,
                    ThemeKind::Dark,
                    Default::default(),
                    &stream,
                    Duration::ZERO,
                );
                assert!(line.width() <= usize::from(width - 2));
                line.to_string().contains(fragment)
            })
            .unwrap()
    };
    let widths = [
        "G",
        "cache",
        "cost",
        "agents",
        "bg done",
        "arbitrate",
        "effort",
        "new v2",
        "ctx",
        "off-peak",
        "cron",
    ]
    .map(minimum_width);
    assert!(
        widths.windows(2).all(|pair| pair[0] < pair[1]),
        "{widths:?}"
    );
}

#[test]
fn peak_countdown_disappears_at_the_transition() {
    let stream = Stream::default();
    let render = |unix_seconds| {
        Status {
            unix_seconds,
            ..Default::default()
        }
        .render(
            120,
            ThemeKind::Dark,
            Default::default(),
            &stream,
            Duration::ZERO,
        )
        .to_string()
    };
    // Unix epoch day was a Thursday. 04:00 UTC is noon in Shanghai.
    assert!(render(14_340).contains("off-peak in 1m"));
    assert!(render(14_399).contains("off-peak in <1m"));
    let off_peak = render(14_400);
    assert!(off_peak.contains("off-peak"));
    assert!(!off_peak.contains("off-peak in"));
}

#[test]
fn stopping_partial_turn_keeps_first_sample_and_elapsed_without_counting_turn() {
    let mut stats = Stats::default();
    assert!(stats.exit_summary(UsageSnapshot::default()).is_empty());
    stats.start_turn(Duration::ZERO);
    stats.first_token(Duration::from_millis(500));
    stats.first_token(Duration::from_secs(1));
    stats.stop(Duration::from_secs(2));
    stats.stop(Duration::from_secs(10));
    let lines = stats.exit_summary(UsageSnapshot::default());
    assert!(lines[0].starts_with("· 0 turns · 0 tools"));
    assert_eq!(lines[1], "· llm 2s · first-token avg 0.5s");
    assert_eq!(stats.last_turn_elapsed, Some(Duration::from_secs(2)));
}
