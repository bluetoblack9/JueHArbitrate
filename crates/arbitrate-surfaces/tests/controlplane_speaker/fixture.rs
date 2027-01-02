//! Reuse the test executable so the timed checks never include cold compilation.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) const CHILD_ROOT: &str = "ARBITRATE_SPEAKER_PLAYER_FIXTURE";

pub(super) fn maybe_run() {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else { return };
    if first == "--routine-fixture" {
        if args.next().is_some_and(|arg| arg == "fail") {
            std::process::exit(7);
        }
        println!("finished");
        std::process::exit(0);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Some(root) = std::env::var_os(CHILD_ROOT)
        && std::path::Path::new(&first)
            .extension()
            .is_some_and(|ext| ext == "wav")
    {
        let record = format!(
            "{}\n{}\n{}\n",
            std::process::id(),
            1 + args.count(),
            first.to_string_lossy()
        );
        std::fs::write(std::path::PathBuf::from(root).join("player-args"), record).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
        std::process::exit(0);
    }
}
