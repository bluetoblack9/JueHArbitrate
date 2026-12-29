mod support;

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use arbitrate_tools::routines::{
    job::{Job, NotifyPolicy, Status},
    schedule::Schedule,
    store::{CreateOptions, Store},
};

const SAMPLE_COUNT: usize = 30;
const P95_BUDGET: Duration = Duration::from_secs(1);

enum Fixture {
    Fresh,
    EmptyTable,
    FutureJob,
}

impl Fixture {
    fn name(&self) -> &'static str {
        match self {
            Self::Fresh => "fresh-root",
            Self::EmptyTable => "empty-table",
            Self::FutureJob => "future-job",
        }
    }

    fn prepare(&self, home: &Path) {
        let jobs = home.join("cron/jobs.jsonl");
        match self {
            Self::Fresh => {}
            Self::EmptyTable => {
                fs::create_dir_all(home.join("cron")).unwrap();
                fs::write(jobs, "").unwrap();
            }
            Self::FutureJob => {
                Store::new(jobs)
                    .create(
                        Job {
                            name: "future".into(),
                            schedule: Schedule::parse("@weekly").unwrap(),
                            prompt: "future fixture".into(),
                            project_root: String::new(),
                            created_at: 0,
                            next_run_at: None,
                            last_run_at: None,
                            last_run_id: String::new(),
                            last_status: Status::Scheduled,
                            last_error: String::new(),
                            max_runs: 0,
                            run_count: 0,
                            yolo: false,
                            notify: NotifyPolicy::Never,
                            autopilot: false,
                            goal: false,
                        },
                        CreateOptions::default(),
                    )
                    .unwrap();
            }
        }
    }
}

#[test]
#[ignore = "run explicitly against the release binary to measure cold process startup"]
fn idle_tick_meets_the_cold_process_budget() {
    assert!(!cfg!(debug_assertions), "measure with cargo test --release");
    let root = support::TempRoot::new("cron-idle");
    println!(
        "arbitrate {} revision={} {}-{} logical_parallelism={:?}",
        env!("CARGO_PKG_VERSION"),
        std::env::var("ARBITRATE_BENCH_REV")
            .as_deref()
            .unwrap_or("not supplied"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism(),
    );
    let mut results = Vec::new();
    for fixture in [Fixture::Fresh, Fixture::EmptyTable, Fixture::FutureJob] {
        let mut samples = Vec::with_capacity(SAMPLE_COUNT);
        for index in 0..SAMPLE_COUNT {
            let home = root.path.join(format!("{}-{index:02}", fixture.name()));
            fixture.prepare(&home);
            let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
            command
                .env("SEEK_HOME", &home)
                .current_dir(&root.path)
                .args(["cron", "tick"]);
            let start = Instant::now();
            let output = command.output().unwrap();
            samples.push(start.elapsed());
            assert!(
                output.status.success() && output.stdout.is_empty() && output.stderr.is_empty(),
                "{} sample {index}: {output:?}",
                fixture.name(),
            );
            let runs = home.join("cron/runs");
            if runs.exists() {
                assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
            }
        }
        println!("{} samples={samples:?}", fixture.name());
        samples.sort_unstable();
        let p50 = (samples[14] + samples[15]) / 2;
        let p95 = samples[28];
        println!("{} p50={p50:?} p95={p95:?}", fixture.name());
        results.push((fixture.name(), p95));
    }
    for (fixture, p95) in results {
        assert!(
            p95 <= P95_BUDGET,
            "{fixture} p95 {p95:?} exceeded {P95_BUDGET:?}"
        );
    }
}
