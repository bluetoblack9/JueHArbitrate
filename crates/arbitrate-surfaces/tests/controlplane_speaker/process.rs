use std::fs::{self, File};
use std::path::Path;
use std::process::Stdio;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

pub(super) fn run(command: &mut Command, log: &Path, timeout: Duration) {
    let output = File::create(log).unwrap();
    command.stdout(output.try_clone().unwrap()).stderr(output);
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().unwrap();
    match wait(&mut child, timeout) {
        Ok(Some(status)) if status.success() => return,
        result => {
            // try_wait already reaped a completed child. Its group ID can be reused.
            if !matches!(result, Ok(Some(_))) {
                terminate(&mut child);
            }
            panic!(
                "{command:?} failed or exceeded {timeout:?}: {result:?}\n{}",
                fs::read_to_string(log).unwrap()
            );
        }
    }
}

fn wait(child: &mut Child, timeout: Duration) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn terminate(child: &mut Child) {
    {
        // Use the OS utility directly to terminate the isolated fixture process group.
        let _ = signal(&format!("-{}", child.id()), "-KILL");
    }
    let _ = child.kill();
    let _ = wait(child, Duration::from_secs(5));
}

fn signal(pid: &str, signal: &str) -> std::io::Result<bool> {
    let mut command = Command::new("/bin/kill")
        .args([signal, "--", pid])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    match wait(&mut command, Duration::from_secs(5)) {
        Ok(Some(status)) => Ok(status.success()),
        result => {
            let _ = command.kill();
            let _ = wait(&mut command, Duration::from_secs(5));
            Err(std::io::Error::other(format!(
                "process signal check failed: {result:?}"
            )))
        }
    }
}

pub(super) fn process_exists(pid: &str) -> bool {
    signal(pid, "-0").unwrap()
}
