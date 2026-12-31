use super::*;

fn usage(hit: i64, miss: i64) -> Usage {
    Usage {
        prompt_cache_hit_tokens: hit,
        prompt_cache_miss_tokens: miss,
        prompt_tokens: 17,
        completion_tokens: 5,
        total_tokens: 29,
    }
}

#[test]
fn report_thresholds_and_usage_are_independent_of_stream_progress() {
    for (n, h, m, pass, after) in [
        (0, 0, 0, false, 0.),
        (5, 300, 200, true, 0.),
        (6, 300, 300, false, 0.),
        (6, 310, 200, true, 1.),
        (50, 600, 400, true, 0.6),
        (50, 59999, 40001, false, 59699.0 / 99500.0),
    ] {
        let mut stats = Stats::default();
        for index in 0..n {
            stats.observe(Event::TurnEnd {
                index,
                tool_calls: 0,
                usage: Usage::default(),
            });
        }
        stats.observe(Event::AgentEnd {
            turns: n,
            tool_calls: 0,
            usage: Usage::default(),
        });
        assert_eq!(stats.finish(false, false), None);
        let fifth = (n >= 5).then(|| usage(300, 200));
        let report = stats.report(
            preset("self-hosting").unwrap(),
            Duration::from_micros(1234500),
            usage(h, m),
            fifth,
        );
        let obj = serde_json::to_value(report).unwrap();
        assert_eq!(obj["thresholds_met"], pass);
        assert_eq!(obj["turns"], n);
        assert_eq!(obj["total_tokens"], 29);
        assert_eq!(obj["fim_usage_ratio"], 0.0);
        assert_eq!(obj["elapsed"], "1.235s");
        assert_eq!(obj["elapsed_sec"], 1.2345);
        assert_eq!(obj.as_object().unwrap().len(), 18);
        assert!(obj.get("errors").is_none());
        assert_eq!(obj["cache_hit_ratio_after_turn_5"], after);
    }
}

#[test]
fn tool_starts_errors_and_host_failures_are_accounted_separately() {
    let mut stats = Stats::default();
    for name in ["fim_complete", "fim_complete_extra", "read"] {
        stats.observe(Event::ToolExecStart {
            call_id: "id".into(),
            name: name.into(),
            args: String::new(),
        });
        stats.observe(Event::ToolExecEnd {
            call_id: "id".into(),
            name: name.into(),
            args: String::new(),
            result: String::new(),
            err: Some("failed".into()),
        });
    }
    for err in ["first", "second"] {
        stats.observe(Event::ErrorEvent { err: err.into() });
    }
    assert_eq!(stats.finish(false, false), None);
    let report = stats.report(
        preset("fim-patch").unwrap(),
        Duration::from_secs(60),
        usage(400, 210),
        Some(usage(400, 200)),
    );
    assert_eq!(report.elapsed, "1m0s");
    assert_eq!(report.cache_hit_ratio_after_turn_5, 0.);
    assert_eq!(report.fim_calls, 1);
    assert_eq!(report.fim_usage_ratio, 1. / 3.);
    assert_eq!(report.errors, ["first", "second"]);
    assert!(report.thresholds_met);
    assert_eq!(report.status, "fail");
    assert!(Stats::default().finish(false, false).is_some());
    for (cancel, commit) in [(true, false), (false, true)] {
        let mut stats = Stats {
            ended: true,
            ..Default::default()
        };
        assert!(stats.finish(cancel, commit).is_some());
        assert_eq!(
            stats
                .report(
                    preset("self-hosting").unwrap(),
                    Duration::ZERO,
                    usage(1, 0),
                    None
                )
                .status,
            "fail"
        );
    }
    assert_eq!(elapsed_text(Duration::ZERO), "0s");
    assert_eq!(elapsed_text(Duration::from_millis(123)), "123ms");
    assert_eq!(elapsed_text(Duration::from_millis(3600120)), "1h0m0.12s");
}
