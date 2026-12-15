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
use std::{env, process::Command, time::Duration};

pub fn command(root: &TempRoot, server: &MockHttp, args: &[&str]) -> Command {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args(["--exact", "host::dispatch", "--nocapture"])
        .current_dir(root.project("cwd"))
        .env_clear()
        .env("SEEK_HOME", root.path.join("home"))
        .env("SEEK_SESSIONS_DIR", root.path.join("sessions"))
        .env("SEEK_OPENCODE_CATALOG", "0")
        .env("TEST_ENDPOINT", format!("http://{}", server.addr))
        .env("TEST_FLAGS", serde_json::to_string(args).unwrap());
    for key in ["PATH", "SystemRoot", "COMSPEC", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

#[test]
fn dispatch() {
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
            endpoint: Some(env::var("TEST_ENDPOINT").unwrap().parse().unwrap()),
            catalog,
            terminal: Some(env::var_os("TEST_TTY").is_some()),
        };
        let (source, _) = CancelSource::new();
        let code = run_with(flags, host, &source).await;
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
