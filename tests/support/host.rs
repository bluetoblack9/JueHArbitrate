//! Run the same headless dispatcher in a separate process so cwd, environment,
//! signal state and catalogue overrides cannot leak between tests.
use crate::support::{TempRoot, mock_http::MockHttp};
use arbitrate::cli::{
    args::Flags,
    headless::{Host, run_with},
};
use arbitrate_llm::{
    opencatalog::{CatalogClient, Catalogue},
    transport::TransportClient,
};
use arbitrate_tools::cancel::CancelSource;
use std::{env, fs, io::Write, path::PathBuf, process::Command, time::Duration};

pub fn command(root: &TempRoot, server: &MockHttp, args: &[&str]) -> Command {
    let mut cmd = crate::support::isolated_command(env::current_exe().unwrap());
    cmd.args(["--exact", "host::dispatch", "--nocapture"])
        .current_dir(root.project("cwd"))
        .env("SEEK_HOME", root.path.join("home"))
        .env("SEEK_SESSIONS_DIR", root.path.join("sessions"))
        .env("SEEK_OPENCODE_CATALOG", "0")
        .env("TEST_ENDPOINT", format!("http://{}", server.addr))
        .env("TEST_FLAGS", serde_json::to_string(args).unwrap());
    cmd
}

#[test]
fn dispatch() {
    if let Ok(marker) = env::var("TEST_HOOK_MARKER") {
        if marker != "check" {
            assert_eq!(env::var("SEEK_EVENT").unwrap(), "pre_prompt_inject");
            assert!(!env::var("SEEK_SESSION_ID").unwrap().is_empty());
            println!("{marker}");
        }
        return;
    }
    let Ok(raw) = env::var("TEST_FLAGS") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&raw).unwrap();
    let flags = Flags::parse(&args).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let code = rt.block_on(async {
        let catalog = env::var("TEST_CATALOG").ok().map(|url| {
            CatalogClient::with_options(
                url.parse().unwrap(),
                TransportClient::new(Default::default(), false).unwrap(),
                Duration::from_secs(10),
            )
            .unwrap()
        });
        let host = Host {
            cron_options: None,
            notifier: env::var_os("TEST_NOTIFICATION").map(|path| {
                let fail = env::var_os("TEST_NOTIFICATION_FAIL").is_some();
                std::sync::Arc::new(move |notice: arbitrate_agent::Notification| {
                    let mut log = fs::File::create_new(&path)
                        .expect("notification callback must run exactly once per invocation");
                    write!(log, "{}\n{}\n{}", notice.event, notice.title, notice.body).unwrap();
                    Box::pin(async move {
                        if fail {
                            Err("fixture delivery failure".to_owned())
                        } else {
                            Ok(())
                        }
                    })
                        as std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
                }) as arbitrate::cli::headless::Notifier
            }),
            terminal_script: env::var_os("TEST_TTY").map(|_| {
                env::var("TEST_INPUT")
                    .unwrap_or_else(|_| "/exit".into())
                    .lines()
                    .map(String::from)
                    .collect()
            }),
            endpoint: Some(env::var("TEST_ENDPOINT").unwrap().parse().unwrap()),
            catalog,
            worktree_gc_timeout: env::var("TEST_WORKTREE_GC_MS")
                .ok()
                .map(|value| Duration::from_millis(value.parse().unwrap())),
            terminal: Some(env::var_os("TEST_TTY").is_some()),
            hook_executor: env::var_os("TEST_HOOK_CHILD")
                .map(|_| std::sync::Arc::new(HookChild) as std::sync::Arc<dyn ProcessExecutor>),
        };
        let (source, _) = CancelSource::new();
        let run = run_with(flags, host, &source);
        let code = if let Some(marker) = env::var_os("TEST_CANCEL_FILE") {
            let marker = PathBuf::from(marker);
            let wait_for_marker = async {
                while !marker.try_exists().unwrap() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::pin!(run);
            tokio::select! {
                code = &mut run => code,
                result = tokio::time::timeout(Duration::from_secs(30), wait_for_marker) => {
                    result.expect("cancellation marker was never created");
                    source.cancel();
                    tokio::time::timeout(Duration::from_secs(10), &mut run)
                        .await
                        .expect("dispatcher did not finish after cancellation")
                }
            }
        } else {
            run.await
        };
        if let Ok(model) = env::var("TEST_EXPECT_CACHED") {
            assert!(
                Catalogue::new()
                    .snapshot()
                    .models
                    .iter()
                    .any(|m| m.id == model)
            );
        }
        code
    });
    std::process::exit(code)
}

use arbitrate_agent::hooks::{
    HookFuture, NativeProcessExecutor, ProcessCommand, ProcessExecutor, ProcessOutput,
};
use arbitrate_tools::cancel::CancelSignal;

// Exercise the native child lifecycle even on runners without a working Bash.
// The executable only accepts the two literal commands owned by the fixture.
struct HookChild;
impl ProcessExecutor for HookChild {
    fn run<'a>(
        &'a self,
        mut request: ProcessCommand,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ProcessOutput> {
        assert_eq!(request.program, std::path::Path::new("bash"));
        let marker = match request.args.last().unwrap().as_str() {
            "echo PRE_APPROVED_CONTEXT" => "PRE_APPROVED_CONTEXT",
            "echo INDEPENDENT_USER" => "INDEPENDENT_USER",
            other => panic!("unexpected fixture hook {other}"),
        };
        let check = request.args[0] == "-n";
        request.program = env::current_exe().unwrap();
        request.args = vec![
            "--exact".into(),
            "host::dispatch".into(),
            "--nocapture".into(),
        ];
        request.env.push((
            "TEST_HOOK_MARKER".into(),
            if check { "check" } else { marker }.into(),
        ));
        NativeProcessExecutor.run(request, cancel)
    }
}
