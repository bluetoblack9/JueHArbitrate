use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_tools::routines::job::{Job, NotifyPolicy, Status};
use arbitrate_tools::routines::notify::{
    dispatch_terminal_notifications, noop_notifier, should_notify,
};
use arbitrate_tools::routines::schedule::Schedule;
use arbitrate_tools::routines::subprocess::default_subprocess_spec;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-subproc-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn base_job() -> Job {
    Job {
        name: "j".into(),
        schedule: Schedule::parse("@hourly").unwrap(),
        prompt: "check repo".into(),
        project_root: String::new(),
        created_at: 1_780_000_000,
        next_run_at: Some(1_780_003_600),
        last_run_at: None,
        last_run_id: String::new(),
        last_status: Status::Scheduled,
        last_error: String::new(),
        max_runs: 0,
        run_count: 0,
        yolo: false,
        notify: NotifyPolicy::Always,
        autopilot: false,
        goal: false,
    }
}

#[test]
fn default_subprocess_spec_maps_plain_goal_autopilot_and_env_overlay() {
    let dir = TempDir::new().unwrap();
    let bin = Path::new("/usr/local/bin/arbitrate");
    let missing_env = dir.path().join("env");
    let base_env = vec![
        ("DEEPSEEK_API_KEY".into(), "sk-base".into()),
        ("PATH".into(), "/usr/bin".into()),
    ];

    // Plain without yolo.
    let mut j = base_job();
    let spec = default_subprocess_spec(bin, &missing_env, &base_env, &j).unwrap();
    assert_eq!(spec.program, bin);
    assert_eq!(
        spec.args,
        vec!["-p", "check repo", "--no-save", "--no-cron-tick"]
    );
    assert_eq!(spec.cwd, None);
    let env = spec.env.as_ref().expect("explicit env must be set");
    assert!(env.contains(&("DEEPSEEK_API_KEY".into(), "sk-base".into())));

    // Plain with yolo + project_root.
    j.yolo = true;
    j.project_root = "/tmp/my-repo".into();
    let spec = default_subprocess_spec(bin, &missing_env, &base_env, &j).unwrap();
    assert_eq!(
        spec.args,
        vec!["-p", "check repo", "--no-save", "--no-cron-tick", "--yolo"]
    );
    assert_eq!(spec.cwd, Some(PathBuf::from("/tmp/my-repo")));

    // Goal job (--no-cron-tick precedes subcommand).
    j.goal = true;
    let spec = default_subprocess_spec(bin, &missing_env, &base_env, &j).unwrap();
    assert_eq!(
        spec.args,
        vec!["--no-cron-tick", "goal", "run", "check repo"]
    );

    // Autopilot takes priority over goal.
    j.autopilot = true;
    let spec = default_subprocess_spec(bin, &missing_env, &base_env, &j).unwrap();
    assert_eq!(
        spec.args,
        vec!["--no-cron-tick", "autopilot", "run", "check repo"]
    );

    // Env overlay overrides API key without childenv scrubbing, while filtering
    // OS pseudo-entries such as Windows hidden drive-cwd vars (`=C:`, `=::`).
    let overlay_path = dir.path().join("env");
    std::fs::write(&overlay_path, "DEEPSEEK_API_KEY=sk-override\nEXTRA=1\n").unwrap();
    let mut base_with_hidden = base_env.clone();
    base_with_hidden.push(("=C:".into(), "C:\\work".into()));
    base_with_hidden.push(("=::".into(), "::\\".into()));
    let spec = default_subprocess_spec(bin, &overlay_path, &base_with_hidden, &j).unwrap();
    let env = spec.env.unwrap();
    assert!(env.contains(&("DEEPSEEK_API_KEY".into(), "sk-override".into())));
    assert!(!env.contains(&("DEEPSEEK_API_KEY".into(), "sk-base".into())));
    assert!(env.contains(&("EXTRA".into(), "1".into())));
    assert!(
        env.iter().all(|(k, _)| !k.contains('=')),
        "Windows hidden =X: pseudo-vars must be filtered before spawn"
    );

    // Malformed env overlay is fatal.
    std::fs::write(&overlay_path, "BAD_LINE_WITHOUT_EQ\n").unwrap();
    assert!(default_subprocess_spec(bin, &overlay_path, &base_env, &j).is_err());
}

#[tokio::test]
async fn notify_policy_and_panic_isolated_dispatch() {
    assert!(should_notify(NotifyPolicy::Always, Status::Completed));
    assert!(should_notify(NotifyPolicy::Always, Status::Failed));
    assert!(!should_notify(NotifyPolicy::OnFailure, Status::Completed));
    assert!(should_notify(NotifyPolicy::OnFailure, Status::Failed));
    assert!(should_notify(NotifyPolicy::OnFailure, Status::Killed));
    assert!(!should_notify(NotifyPolicy::Never, Status::Failed));

    assert!(noop_notifier()("t", "b").is_ok());

    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let w_log = Arc::clone(&log);
    let s_log = Arc::clone(&log);

    // Notifier panics, webhook & speaker MUST still run synchronously to completion.
    dispatch_terminal_notifications(
        Some(Arc::new(|_, _| panic!("notifier boom"))),
        true,
        Some(Arc::new(move |ev, t, b| {
            w_log.lock().unwrap().push(format!("webhook:{ev}:{t}:{b}"));
            Box::pin(async {})
        })),
        Some(Arc::new(move |ev, t, b| {
            s_log.lock().unwrap().push(format!("speaker:{ev}:{t}:{b}"));
        })),
        "cron.completed".into(),
        "title".into(),
        "body".into(),
    )
    .await;

    let recorded = log.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "webhook:cron.completed:title:body",
            "speaker:cron.completed:title:body",
        ]
    );

    // Webhook panicking + notify_enabled=false: notifier skipped, speaker still runs.
    let log2 = Arc::new(Mutex::new(Vec::<String>::new()));
    let n2 = Arc::clone(&log2);
    let s2 = Arc::clone(&log2);
    dispatch_terminal_notifications(
        Some(Arc::new(move |_, _| {
            n2.lock().unwrap().push("notify-should-not-run".into());
            Ok(())
        })),
        false,
        Some(Arc::new(|_, _, _| panic!("webhook boom"))),
        Some(Arc::new(move |ev, _, _| {
            s2.lock().unwrap().push(format!("speaker:{ev}"));
        })),
        "cron.failed".into(),
        "title".into(),
        "body".into(),
    )
    .await;
    assert_eq!(log2.lock().unwrap().as_slice(), ["speaker:cron.failed"]);
}
