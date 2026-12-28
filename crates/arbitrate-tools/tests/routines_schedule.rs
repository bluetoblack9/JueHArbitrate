use arbitrate_tools::routines::job::{
    Job, NotifyPolicy, SCHEMA_VERSION, Status, validate_name, validate_notify,
};
use arbitrate_tools::routines::schedule::{MIN_SCHEDULE_SECS, Schedule, format_go_duration_secs};

/// Pure-std UTC timestamp helper matching Howard Hinnant's civil calendar (exact UTC seconds).
fn utc(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second)
}

#[test]
fn parse_schedule_happy_aliases() {
    for (raw, want) in [
        ("@hourly", 3_600),
        ("@daily", 86_400),
        ("@midnight", 86_400),
        ("@weekly", 7 * 86_400),
    ] {
        let sched = Schedule::parse(raw).unwrap_or_else(|e| panic!("parse {raw:?}: {e}"));
        assert_eq!(sched.every_secs(), Some(want), "{raw}");
        assert_eq!(sched.raw(), raw);
        assert!(sched.cron().is_none());
        assert!(!sched.is_zero());
    }
}

#[test]
fn parse_schedule_every_with_go_duration() {
    for (raw, want) in [
        ("@every 1m", 60),
        ("@every 5m", 300),
        ("@every 30m", 1_800),
        ("@every 1h", 3_600),
        ("@every 2h30m", 9_000),
        ("@every 24h", 86_400),
        ("@every 168h", 168 * 3_600),
        ("@every 1.5m", 90),
        ("@every 90s", 90),
        ("@every 1m0s", 60),
    ] {
        let sched = Schedule::parse(raw).unwrap_or_else(|e| panic!("parse {raw:?}: {e}"));
        assert_eq!(sched.every_secs(), Some(want), "{raw}");
        assert_eq!(sched.raw(), raw);
    }
}

#[test]
fn parse_schedule_below_minimum_and_subsecond_rejected() {
    assert_eq!(MIN_SCHEDULE_SECS, 60);
    for raw in [
        "@every 1ns",
        "@every 100ms",
        "@every 30s",
        "@every 59s",
        "@every 59.9s",
    ] {
        let err = Schedule::parse(raw).expect_err(&format!("{raw} must fail"));
        assert!(
            err.to_string().contains("minimum is"),
            "{raw}: error should mention minimum: {err}"
        );
    }
    for raw in ["@every 1m500ms", "@every 60.5s", "@every 0s", "@every -5m"] {
        assert!(Schedule::parse(raw).is_err(), "{raw} must fail");
    }
}

#[test]
fn parse_schedule_empty_whitespace_and_unknown_format() {
    for raw in ["", "   ", "\t\n"] {
        let err = Schedule::parse(raw).expect_err("empty must fail");
        assert!(err.to_string().contains("@every"), "{err}");
    }
    for raw in [
        "every 5m",
        "@yearly",
        "@every",
        "@every ",
        "@every notvalid",
        "@every 5d",
    ] {
        assert!(Schedule::parse(raw).is_err(), "{raw} must fail");
    }
}

#[test]
fn parse_cron_valid_names_and_whitespace() {
    for raw in [
        "* * * * *",
        "0 9 * * *",
        "30 6 * * 1-5",
        "0 0 1 1 *",
        "15 14 1 * *",
        "0 22 * * 1-5",
        "*/15 * * * *",
        "0 */2 * * *",
        "0 0 */3 * *",
        "1,2,3 9 * * *",
        "0-30 9 * * *",
        "1-10/3 9 * * *",
        "0 9 1-15 */2 1-5",
        "0 0 * jan *",
        "0 0 * JAN-DEC *",
        "0 9 * * mon-fri",
        "0 9 * * fri-mon", // lo > hi swapped per upstream schedule.go:230-235
        "0 0 * jun,dec *",
        "30 6 * * mon,wed,fri",
        "0\t9\t*\t*\t*",
        "0  9  *  *  *",
    ] {
        let sched = Schedule::parse(raw).unwrap_or_else(|e| panic!("parse {raw:?}: {e}"));
        assert!(sched.cron().is_some(), "{raw}");
        assert_eq!(sched.every_secs(), None);
        assert_eq!(sched.raw(), raw);
    }
}

#[test]
fn parse_cron_invalid_expressions() {
    for raw in [
        "* * * *",      // 4 fields
        "* * * * * *",  // 6 fields
        "70 * * * *",   // minute out of range
        "* 25 * * *",   // hour out of range
        "* * 0 * *",    // day-of-month below 1
        "* * 32 * *",   // day-of-month out of range
        "* * * 0 *",    // month below 1
        "* * * 13 *",   // month out of range
        "* * * * 7",    // day-of-week 7 rejected (0-6 only)
        "*/* * * * *",  // bad step
        "*/ * * * *",   // empty step
        "*/0 * * * *",  // zero step
        "1-5/ * * * *", // empty range step
        "5-1 * * * *",  // reversed numeric range
        "a * * * *",    // non-numeric
    ] {
        let err = Schedule::parse(raw).expect_err(&format!("{raw} must fail"));
        assert!(
            err.to_string().contains("routines:"),
            "{raw}: error should mention routines: {err}"
        );
    }
}

#[test]
fn schedule_next_every_and_zero() {
    let zero = Schedule::default();
    assert!(zero.is_zero());
    assert_eq!(zero.next(utc(2026, 5, 28, 9, 0, 0)), None);

    let hourly = Schedule::parse("@every 1h").unwrap();
    let base = utc(2026, 5, 28, 9, 0, 0);
    assert_eq!(hourly.next(base), Some(utc(2026, 5, 28, 10, 0, 0)));

    let half = Schedule::parse("@every 30m").unwrap();
    let first = half.next(base).unwrap();
    let second = half.next(first).unwrap();
    assert_eq!(first, utc(2026, 5, 28, 9, 30, 0));
    assert_eq!(second, utc(2026, 5, 28, 10, 0, 0));
}

#[test]
fn cron_next_boundaries_and_dom_and_dow_semantics() {
    // Every minute strictly after non-zero second
    let every_min = Schedule::parse("* * * * *").unwrap();
    let first = every_min.next(utc(2026, 5, 28, 9, 0, 30)).unwrap();
    assert_eq!(first, utc(2026, 5, 28, 9, 1, 0));
    assert_eq!(every_min.next(first), Some(utc(2026, 5, 28, 9, 2, 0)));

    // Specific daily time
    let daily_630 = Schedule::parse("30 6 * * *").unwrap();
    assert_eq!(
        daily_630.next(utc(2026, 5, 28, 5, 0, 0)),
        Some(utc(2026, 5, 28, 6, 30, 0))
    );
    assert_eq!(
        daily_630.next(utc(2026, 5, 28, 7, 0, 0)),
        Some(utc(2026, 5, 29, 6, 30, 0))
    );

    // Step every 15m + hour rollover
    let step15 = Schedule::parse("*/15 * * * *").unwrap();
    assert_eq!(
        step15.next(utc(2026, 5, 28, 9, 3, 0)),
        Some(utc(2026, 5, 28, 9, 15, 0))
    );
    assert_eq!(
        step15.next(utc(2026, 5, 28, 9, 46, 0)),
        Some(utc(2026, 5, 28, 10, 0, 0))
    );

    // Weekday only: 2026-05-29 is Friday, next mon-fri 09:00 after Friday 10:00 is Monday 2026-06-01
    let weekdays = Schedule::parse("0 9 * * mon-fri").unwrap();
    assert_eq!(
        weekdays.next(utc(2026, 5, 29, 10, 0, 0)),
        Some(utc(2026, 6, 1, 9, 0, 0))
    );

    // Month boundary + leap year Feb 29 (2028 is leap year)
    let leap_day = Schedule::parse("0 0 29 2 *").unwrap();
    assert_eq!(
        leap_day.next(utc(2026, 3, 1, 0, 0, 0)),
        Some(utc(2028, 2, 29, 0, 0, 0))
    );

    // Year boundary
    let new_year = Schedule::parse("0 0 1 1 *").unwrap();
    assert_eq!(
        new_year.next(utc(2026, 12, 31, 23, 59, 0)),
        Some(utc(2027, 1, 1, 0, 0, 0))
    );

    // Comma list & range/step (1-10/3 -> minutes 1, 4, 7, 10)
    let range_step = Schedule::parse("1-10/3 9 * * *").unwrap();
    assert_eq!(
        range_step.next(utc(2026, 5, 28, 9, 1, 0)),
        Some(utc(2026, 5, 28, 9, 4, 0))
    );
    assert_eq!(
        range_step.next(utc(2026, 5, 28, 9, 7, 0)),
        Some(utc(2026, 5, 28, 9, 10, 0))
    );

    // DOM && DOW logical AND semantics: day=15 AND Monday (1)
    // 2026-06-15 is Monday!
    let dom_and_dow = Schedule::parse("0 12 15 6 1").unwrap();
    assert_eq!(
        dom_and_dow.next(utc(2026, 6, 1, 0, 0, 0)),
        Some(utc(2026, 6, 15, 12, 0, 0))
    );
    // 2026-06-15 is Monday (1), NOT Tuesday (2), so day=15 AND dow=2 skips 2026-06-15
    // and lands on 2027-06-15 (which is Tuesday).
    let dom_and_tue = Schedule::parse("0 12 15 6 2").unwrap();
    assert_eq!(
        dom_and_tue.next(utc(2026, 6, 1, 0, 0, 0)),
        Some(utc(2027, 6, 15, 12, 0, 0))
    );
}

#[test]
fn format_go_duration_secs_round_trips() {
    for (secs, want) in [
        (60, "1m0s"),
        (90, "1m30s"),
        (300, "5m0s"),
        (3_600, "1h0m0s"),
        (3_661, "1h1m1s"),
        (86_400, "24h0m0s"),
    ] {
        let formatted = format_go_duration_secs(secs);
        assert_eq!(formatted, want);
        let parsed = Schedule::parse(&format!("@every {formatted}")).unwrap();
        assert_eq!(parsed.every_secs(), Some(secs));
    }
}

#[test]
fn validate_name_notify_and_job_v1_round_trip() {
    for ok in ["a", "daily-report", "job_01", &"a".repeat(64)] {
        assert!(validate_name(ok).is_ok(), "{ok} should pass");
    }
    for bad in [
        "",
        "-dash",
        "_under",
        "../escape",
        "a/b",
        "a\\b",
        "has space",
        "中文",
        &"a".repeat(65),
    ] {
        assert!(validate_name(bad).is_err(), "{bad:?} should fail");
    }

    assert_eq!(validate_notify("").unwrap(), NotifyPolicy::Always);
    assert_eq!(validate_notify("always").unwrap(), NotifyPolicy::Always);
    assert_eq!(
        validate_notify("on_failure").unwrap(),
        NotifyPolicy::OnFailure
    );
    assert_eq!(validate_notify("never").unwrap(), NotifyPolicy::Never);
    for bad in ["ALWAYS", "sometimes", "yes"] {
        assert!(validate_notify(bad).is_err(), "{bad} should fail");
    }

    let job = Job {
        name: "morning".into(),
        schedule: Schedule::parse("0 9 * * mon-fri").unwrap(),
        prompt: "check CI".into(),
        project_root: "/tmp/proj".into(),
        created_at: utc(2026, 5, 28, 9, 0, 0),
        next_run_at: Some(utc(2026, 5, 29, 9, 0, 0)),
        last_run_at: Some(utc(2026, 5, 28, 9, 0, 5)),
        last_run_id: "20260528-090005-0123456789abcdef".into(),
        last_status: Status::Completed,
        last_error: String::new(),
        max_runs: 5,
        run_count: 1,
        yolo: true,
        notify: NotifyPolicy::OnFailure,
        autopilot: false,
        goal: true,
    };
    let line = job.to_v1_json_line().unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["schema_version"], SCHEMA_VERSION);
    assert_eq!(v["schedule"], "0 9 * * mon-fri");
    assert_eq!(v["last_status"], "completed");
    assert_eq!(v["notify"], "on_failure");
    assert_eq!(v["goal"], true);
    assert!(v.get("autopilot").is_none());

    let parsed = Job::from_v1_json_line(&line).unwrap();
    assert_eq!(parsed, job);

    // Autopilot job round-trip and long fractional @every duration without overflow.
    let mut auto_job = job.clone();
    auto_job.autopilot = true;
    auto_job.goal = false;
    let auto_line = auto_job.to_v1_json_line().unwrap();
    let auto_v: serde_json::Value = serde_json::from_str(&auto_line).unwrap();
    assert_eq!(auto_v["autopilot"], true);
    assert!(auto_v.get("goal").is_none());
    assert_eq!(Job::from_v1_json_line(&auto_line).unwrap(), auto_job);

    let mut empty_prompt_job = job.clone();
    empty_prompt_job.prompt.clear();
    assert!(empty_prompt_job.to_v1_json_line().is_err());

    let long_frac = Schedule::parse("@every 1.500000000000000000000000000h").unwrap();
    assert_eq!(long_frac.every_secs(), Some(5_400));

    // Missing or unsupported schema_version and bad schedule must fail loudly
    assert!(Job::from_v1_json_line(r#"{"name":"x","schedule":"@hourly","prompt":"p"}"#).is_err());
    assert!(
        Job::from_v1_json_line(
            r#"{"schema_version":99,"name":"x","schedule":"@hourly","prompt":"p","created_at":1}"#
        )
        .is_err()
    );
    assert!(
        Job::from_v1_json_line(
            r#"{"schema_version":1,"name":"x","schedule":"@every 5s","prompt":"p","created_at":1}"#
        )
        .is_err()
    );
}
