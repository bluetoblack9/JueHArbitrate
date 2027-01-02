use std::time::{Duration, UNIX_EPOCH};

use arbitrate_tools::bgjob::SpawnSpec;
use arbitrate_tools::routines::job::{Job, NotifyPolicy, Status};
use arbitrate_tools::routines::notify::{WebhookDispatcher, dispatch_terminal_notifications};
use arbitrate_tools::routines::schedule::Schedule;
use arbitrate_tools::routines::store::{CreateOptions, Store};
use arbitrate_tools::routines::tick::{TickOptions, tick};

use super::*;

fn spec(program: PathBuf) -> SpawnSpec {
    SpawnSpec {
        program,
        args: vec!["--routine-fixture".into()],
        cwd: None,
        env: None,
    }
}

fn job(name: &str, notify: NotifyPolicy) -> Job {
    Job {
        name: name.into(),
        schedule: Schedule::parse("@every 5m").unwrap(),
        prompt: "work".into(),
        project_root: String::new(),
        created_at: NOW - 600,
        next_run_at: Some(NOW - 1),
        last_run_at: None,
        last_run_id: String::new(),
        last_status: Status::Scheduled,
        last_error: String::new(),
        max_runs: 0,
        run_count: 0,
        yolo: false,
        notify,
        autopilot: false,
        goal: false,
    }
}

pub(super) fn speech_writes_audio_and_usage_with_one_host_blocking_thread() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let dir = TempDir::new();
    let tts = Arc::new(Tts::default());
    let speaker = Arc::new(Speaker::new(dir.config(tts.clone())).unwrap());
    let (_stop, parent) = CancelSource::new();
    let speech = speaker.dispatcher(runtime.handle().clone(), parent);
    let result = runtime.block_on(async {
        let notify = dispatch_terminal_notifications(
            None,
            false,
            None,
            Some(speech),
            "cron.completed".into(),
            "title".into(),
            "body".into(),
        );
        tokio::time::timeout(Duration::from_secs(3), notify).await
    });
    runtime.shutdown_timeout(Duration::from_secs(2));
    result.expect("speaker blocked the host worker");
    assert_eq!(*tts.texts.lock().unwrap(), ["title body"]);
    assert_eq!(dir.files().len(), 1);
    assert_eq!(read_voice_usage(&dir.usage()).unwrap().rows.len(), 1);
}

// Match the CLI. The process recorder and exit waiter need separate blocking
// workers even before the first notification. Isolate the single-slot case above.
#[tokio::main(flavor = "current_thread")]
pub(super) async fn tick_speaks_terminal_cron_and_trigger_events_after_other_channels() {
    let dir = TempDir::new();
    let program = std::env::current_exe().unwrap();
    let root = dir.0.join("cron");
    let store = Arc::new(Store::with_clock(root.join("jobs.jsonl"), Arc::new(|| NOW)));
    for (name, policy) in [
        ("silent", NotifyPolicy::Never),
        ("other", NotifyPolicy::Never),
        ("broken", NotifyPolicy::Always),
    ] {
        store
            .create(job(name, policy), CreateOptions::default())
            .unwrap();
    }
    fs::create_dir(root.join("triggers")).unwrap();
    let trigger_file = fs::File::create(root.join("triggers/task.json")).unwrap();
    use std::io::Write;
    (&trigger_file)
        .write_all(br#"{"trigger_id":"task","prompt":"check"}"#)
        .unwrap();
    trigger_file
        .set_times(
            fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(NOW as u64 - 120)),
        )
        .unwrap();
    drop(trigger_file);

    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let notify = calls.clone();
    let webhook = calls.clone();
    let tts = Arc::new(Tts::default());
    let mut config = dir.config(tts.clone());
    config.limit = 1;
    let speaker = Arc::new(Speaker::new(config).unwrap());
    let (_stop, cancel) = CancelSource::new();
    let speech = speaker.dispatcher(tokio::runtime::Handle::current(), cancel);
    let spoken = calls.clone();

    let step = tick(
        store,
        TickOptions {
            clock: Some(Arc::new(|| {
                (NOW, UNIX_EPOCH + Duration::from_secs(NOW as u64))
            })),
            cron_dir: Some(root),
            subprocess: Some(Arc::new(move |job, _| {
                let mut spec = spec(program.clone());
                // Terminal notifications require a process that actually started.
                if job.name == "broken" {
                    spec.args.push("fail".into());
                }
                Ok(spec)
            })),
            notifier: Some(Arc::new(move |title, _| {
                notify
                    .lock()
                    .unwrap()
                    .push(("desktop".into(), title.into()));
                Ok(())
            })),
            webhook: Some(Arc::new(move |event, title, _| {
                let webhook = webhook.clone();
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    webhook.lock().unwrap().push((event, title));
                })
            })),
            speaker: Some(Arc::new(move |event, title, body| {
                let calls = spoken.lock().unwrap();
                assert!(calls.contains(&(event.into(), title.into())));
                if event == "cron.failed" {
                    let desktop = calls
                        .iter()
                        .position(|(via, t)| via == "desktop" && t == title)
                        .unwrap();
                    let webhook = calls
                        .iter()
                        .position(|(via, t)| via == event && t == title)
                        .unwrap();
                    assert!(desktop < webhook);
                }
                drop(calls);
                speech(event, title, body);
            })),
            ..Default::default()
        },
        None,
    );
    let result = tokio::time::timeout(Duration::from_secs(10), step)
        .await
        .expect("routine notification deadline exceeded")
        .unwrap();
    assert_eq!(result.fired, 3);
    assert_eq!(result.triggers_dispatched, 1);
    let texts = tts.texts.lock().unwrap();
    assert_eq!(texts.len(), 3);
    assert!(
        texts
            .iter()
            .any(|text| text == "arbitrate cron: broken (failed) exit status 7")
    );
    assert!(texts.iter().any(|text| {
        let [a, b] = [
            "arbitrate cron: silent (completed) finished",
            "arbitrate cron: other (completed) finished",
        ];
        text == a || text == b
    }));
    assert!(
        texts
            .iter()
            .any(|text| text == "arbitrate trigger: task (completed) finished")
    );
    let mut keys: Vec<_> = read_voice_usage(&dir.usage())
        .unwrap()
        .rows
        .into_iter()
        .map(|row| row.conv.to_string())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "routines:cron.completed",
            "routines:cron.failed",
            "routines:trigger.completed"
        ]
    );
    assert!(calls.lock().unwrap().iter().all(|(via, title)| {
        via != "desktop" || (!title.contains("silent") && !title.contains("other"))
    }));
}

struct PendingTts(Arc<tokio::sync::Notify>);

impl VoiceTts for PendingTts {
    fn synthesize<'a>(
        &'a self,
        _cancel: CancelSignal,
        _text: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            self.0.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::main(flavor = "current_thread")]
pub(super) async fn routine_speech_resolves_parent_cancellation_on_current_thread_runtime() {
    let dir = TempDir::new();
    let ready = Arc::new(tokio::sync::Notify::new());
    let speaker = Arc::new(Speaker::new(dir.config(Arc::new(PendingTts(ready.clone())))).unwrap());
    let (stop, parent) = CancelSource::new();
    let (_child, signal) = parent.child();
    let dispatch = speaker.dispatcher(tokio::runtime::Handle::current(), signal);
    let webhook: WebhookDispatcher = Arc::new(|_, _, _| Box::pin(async {}));
    let task = tokio::spawn(dispatch_terminal_notifications(
        None,
        false,
        Some(webhook),
        Some(dispatch),
        "cron.completed".into(),
        "title".into(),
        "body".into(),
    ));
    tokio::time::timeout(Duration::from_secs(3), ready.notified())
        .await
        .unwrap();
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert!(dir.files().is_empty());
    assert!(!dir.usage().exists());
}
