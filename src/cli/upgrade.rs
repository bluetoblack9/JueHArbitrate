//! Early CLI dispatch. Upgrade progress is produced once by the service.
use super::args::Flags;
use crate::upgrade::Upgrader;
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::ports::{UpgradeRunOpts, UpgradeService};
use std::io::{self, Write};

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Check,
    Run(UpgradeRunOpts),
}

impl Request {
    pub fn from_flags(flags: &Flags) -> Option<Self> {
        if flags.upgrade || flags.upgrade_force || flags.upgrade_dry_run {
            Some(Self::Run(UpgradeRunOpts {
                allow_dev: flags.upgrade_force,
                dry_run: flags.upgrade_dry_run,
            }))
        } else {
            flags.upgrade_check.then_some(Self::Check)
        }
    }
}

pub async fn run_with_io(
    request: Request,
    current: &str,
    service: &dyn UpgradeService,
    cancel: CancelSignal,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (label, error) = match request {
        Request::Run(opts) => match service.run(opts, cancel).await {
            Ok(_) => return 0,
            Err(e) => ("-upgrade", e),
        },
        Request::Check => match service.check(cancel).await {
            Ok(answer) => {
                let result = match answer {
                    None => writeln!(out, "arbitrate is up to date ({current})"),
                    Some(release) => writeln!(
                        out,
                        "arbitrate update available: {current} → {}\nRun `arbitrate -upgrade` to install.",
                        release.tag
                    ),
                };
                if let Err(e) = result {
                    let _ = writeln!(err, "arbitrate: -upgrade-check: {e}");
                    return 1;
                }
                return 0;
            }
            Err(e) => ("-upgrade-check", e),
        },
    };
    let _ = writeln!(err, "arbitrate: {label}: {error}");
    1
}

async fn interrupt() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _=term.recv()=>{}, _=tokio::signal::ctrl_c()=>{} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

pub(super) async fn run(request: Request) -> i32 {
    let service = Upgrader::new(true).with_progress(|line| {
        let _ = writeln!(io::stderr(), "{line}");
    });
    let (source, cancel) = CancelSource::new();
    let (mut out, mut err) = (io::stdout(), io::stderr());
    let operation = run_with_io(
        request,
        env!("CARGO_PKG_VERSION"),
        &service,
        cancel,
        &mut out,
        &mut err,
    );
    tokio::pin!(operation);
    tokio::select! {
        status=&mut operation=>status,
        _=interrupt()=>{source.cancel();operation.await}
    }
}
