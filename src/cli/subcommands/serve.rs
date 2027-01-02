//! Dedicated control-plane entry point, independent of interactive startup.
use super::super::{
    args::{FlagError, FlagKind, FlagParser},
    help::help_requested,
};
use arbitrate_core::config;
use arbitrate_surfaces::{
    controlplane::{
        BindingStore, DeepSeekVoiceAsr, Executor, ExecutorConfig, FakeFrontend, Frontend, Router,
        RouterConfig, ServeConfig, ServeError, VoiceFrontend, WebConfig, WebFrontend, exit_code,
        serve,
    },
    rpc::methods,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use std::sync::Arc;

const HELP: &str = "arbitrate serve — run the remote control plane

Usage: arbitrate serve --frontend NAME [--frontend NAME ...] [--listen ADDR]

  --frontend NAME   fake, web or voice. Repeat to combine. Voice requires web.
  --listen ADDR     Override serve.web_addr for this run (default 127.0.0.1:8790).
                    Only localhost, loopback and tailnet 100.64.0.0/10 are allowed.

Web prints its private URL to stderr. Protect ~/.arbitrate/serve/web.token
and any logs. Hold the microphone button for up to 120 seconds on localhost
or HTTPS. Voice uses DeepSeek ASR (DEEPSEEK_API_KEY, billed by duration).
Bind each voice:<device> separately with /bind <project path>.

Optional serve section of ~/.arbitrate/config.json (SEEK_HOME overrides the root):
projects, max_concurrency (default 4), yolo (default false), web_addr.
Ctrl+C or SIGTERM drains pending work. Exit 0 on clean shutdown, 1 on
runtime failure or incomplete drain, 2 on bad configuration or loss of all frontends.
";

pub(super) async fn run(args: &[String]) -> i32 {
    if help_requested(args) {
        print!("{HELP}");
        return 0;
    }
    let mut names = Vec::new();
    let flags = FlagParser::parse_with(
        args,
        &[("frontend", FlagKind::String), ("listen", FlagKind::String)],
        |name, value| {
            if name == "frontend" {
                names.push(value.to_owned());
            }
            Ok(())
        },
    );
    let flags = match flags {
        Ok(flags) => flags,
        Err(FlagError::Help) => {
            eprint!("{HELP}");
            return 0;
        }
        Err(FlagError::Invalid(error)) => {
            eprint!("serve: {error}\n{HELP}");
            return 2;
        }
    };
    if let Some(arg) = flags.positional.first() {
        eprintln!("serve: unexpected argument {arg:?}");
        return 2;
    }
    let result = start(names, flags.string("listen").unwrap_or_default()).await;
    match &result {
        Ok(()) => eprintln!("serve: plane down: drained cleanly"),
        Err(error) => eprintln!("serve: {error}"),
    }
    exit_code(result.as_ref().err())
}

fn invalid(error: impl ToString) -> ServeError {
    ServeError::NoFrontends(error.to_string())
}

fn runtime(error: impl ToString) -> ServeError {
    ServeError::Other(error.to_string())
}

fn frontends(
    names: &[String],
    configured: &str,
    listen: &str,
) -> Result<Vec<Arc<dyn Frontend>>, ServeError> {
    if names.is_empty() {
        return Err(invalid("specify at least one --frontend"));
    }
    for name in names {
        match name.as_str() {
            "web" | "voice" | "fake" => (),
            "" => return Err(invalid("empty --frontend name")),
            _ => {
                return Err(invalid(format!(
                    "unknown frontend {name:?} (available: fake, voice, web)"
                )));
            }
        }
    }
    let has_web = names.iter().any(|n| n == "web");
    let has_voice = names.iter().any(|n| n == "voice");
    if has_voice && !has_web {
        return Err(invalid("voice requires --frontend=web"));
    }
    let addr = if listen.is_empty() {
        configured
    } else {
        listen
    };
    if !listen.is_empty() || (has_web && !addr.is_empty()) {
        WebFrontend::parse_addr(addr).map_err(invalid)?;
    }

    // Construct one instance per selected name before sharing either half of
    // the web/voice pair. Repeated entries reach the supervisor for rejection.
    let mut web = WebFrontend::new(WebConfig {
        addr: addr.into(),
        ..Default::default()
    });
    if has_web {
        methods::register_all(web.rpc_registry_mut().map_err(invalid)?);
    }
    let voice = if has_voice {
        let mut voice = VoiceFrontend::new(Arc::new(DeepSeekVoiceAsr::default()));
        voice.attach(&mut web).map_err(invalid)?;
        Some(Arc::new(voice))
    } else {
        None
    };
    let web = Arc::new(web);
    Ok(names
        .iter()
        .map(|name| -> Arc<dyn Frontend> {
            match name.as_str() {
                "web" => web.clone(),
                "voice" => voice.as_ref().expect("voice selected").clone(),
                _ => Arc::new(FakeFrontend::default()),
            }
        })
        .collect())
}

fn parallelism(value: i64) -> Result<usize, ServeError> {
    usize::try_from(value.max(0))
        .ok()
        .filter(|&n| n <= tokio::sync::Semaphore::MAX_PERMITS)
        .ok_or_else(|| invalid("serve.max_concurrency is too large"))
}

async fn start(names: Vec<String>, listen: &str) -> Result<(), ServeError> {
    let cfg = config::load().map_err(invalid)?;
    let yolo = cfg.serve_yolo();
    let options = cfg.serve.unwrap_or_default();
    let fronts = frontends(&names, &options.web_addr, listen)?;
    let max_parallel = parallelism(options.max_concurrency)?;
    let exec = Executor::new(ExecutorConfig {
        binary: std::env::current_exe().map_err(runtime)?,
        max_parallel,
        ..Default::default()
    });
    let store = BindingStore::open().map_err(runtime)?;
    // Keep the receivers alive until the plane has fully drained. In particular,
    // Windows falls back to the default Ctrl+C handler without a live receiver.
    #[cfg(unix)]
    use tokio::signal::unix::{SignalKind, signal};
    #[cfg(unix)]
    let mut interrupt = signal(SignalKind::interrupt()).map_err(runtime)?;
    #[cfg(unix)]
    let mut terminate = signal(SignalKind::terminate()).map_err(runtime)?;
    #[cfg(windows)]
    let mut interrupt = tokio::signal::windows::ctrl_c().map_err(runtime)?;
    let shutdown = async {
        #[cfg(unix)]
        tokio::select! {
            _ = interrupt.recv() => (),
            _ = terminate.recv() => (),
        }
        #[cfg(windows)]
        interrupt.recv().await;
    };
    eprintln!(
        "serve: plane up: frontends=[{}] max_parallel={} yolo={} candidate_projects={}",
        names.join(","),
        exec.max_parallel(),
        yolo,
        options.projects.len()
    );
    let router = Router::new(
        fronts.clone(),
        Arc::new(store),
        Arc::new(exec),
        RouterConfig {
            projects: options.projects,
            yolo,
            ..Default::default()
        },
    );
    let (stop, cancel) = CancelSource::new();
    let plane = serve_plane(cancel, fronts, Arc::new(router));
    tokio::pin!(plane);
    tokio::select! {
        result = &mut plane => result,
        () = shutdown => {
            stop.cancel();
            plane.await
        }
    }
}

async fn serve_plane(
    cancel: CancelSignal,
    fronts: Vec<Arc<dyn Frontend>>,
    router: Arc<Router>,
) -> Result<(), ServeError> {
    serve(
        cancel,
        fronts,
        move |cancel, message| {
            let router = router.clone();
            async move { router.handle(cancel, message).await }
        },
        ServeConfig::default(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_parallelism() {
        for n in [-1, 0, 7] {
            let exec = Executor::new(ExecutorConfig {
                max_parallel: parallelism(n).unwrap(),
                ..Default::default()
            });
            assert_eq!(exec.max_parallel(), if n == 7 { 7 } else { 4 });
        }
        assert!(parallelism(i64::MAX).is_err());
    }

    #[tokio::test]
    async fn injected_stop_drains_fake_plane() {
        let fronts = frontends(&["fake".into()], "unused", "").unwrap();
        let router = Router::new(
            fronts.clone(),
            Arc::new(BindingStore::open_at("unused")),
            Arc::new(Executor::new(Default::default())),
            Default::default(),
        );
        let (stop, cancel) = CancelSource::new();
        stop.cancel();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            serve_plane(cancel, fronts, Arc::new(router)),
        )
        .await
        .unwrap()
        .unwrap();
    }
}
