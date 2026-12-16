use arbitrate_agent::hooksconfig::TrustPreview;
use arbitrate_tools::cancel::CancelSignal;
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    time::Duration,
};

/// A terminal read has no portable cancellation primitive. Keep it off the
/// runtime and stop waiting as soon as shutdown is requested.
pub fn input(cancel: &CancelSignal, line: bool) -> io::Result<String> {
    if cancel.is_cancelled() {
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("arbitrate-stdin".into())
        .spawn(move || {
            let mut data = String::new();
            let read = if line {
                io::stdin().read_line(&mut data)
            } else {
                io::stdin().read_to_string(&mut data)
            };
            let _ = tx.send(read.map(|_| data));
        })?;
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err(io::Error::other("stdin closed")),
        }
    }
}

pub fn approve(preview: TrustPreview<'_>, cancel: &CancelSignal) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    eprintln!(
        "arbitrate: project {} requests {} access\n  {} (sha256: {:.16})",
        preview.project.display(),
        preview.scope.as_str(),
        preview.path.display(),
        preview.sha256
    );
    if let Some(cfg) = preview.hooks {
        for hook in cfg.summaries() {
            eprintln!("  {}: {}", hook.name, hook.command);
        }
    }
    eprint!("Trust this configuration? [y/N] ");
    if io::stderr().flush().is_err() {
        return false;
    }
    input(cancel, true).is_ok_and(|s| {
        !cancel.is_cancelled() && matches!(s.trim().to_ascii_lowercase().as_str(), "yes" | "y")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_agent::hooksconfig::Scope;
    use arbitrate_tools::cancel::CancelSource;
    use std::path::Path;

    #[test]
    fn cancelled_input_and_approve_return_immediately() {
        let (source, signal) = CancelSource::new();
        source.cancel();
        let err = input(&signal, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        for scope in [Scope::Hooks, Scope::Mcp] {
            assert!(!approve(
                TrustPreview {
                    scope,
                    project: Path::new("/proj"),
                    path: Path::new("/proj/.arbitrate/config"),
                    sha256: "0123456789abcdef",
                    hooks: None,
                },
                &signal,
            ));
        }
    }
}
