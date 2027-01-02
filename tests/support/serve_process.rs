//! Bounded waits for command-line and launchd fixtures.
use std::io::{Read, Seek};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

pub fn wait(child: &mut Child, budget: Duration) -> std::io::Result<Option<ExitStatus>> {
    let until = Instant::now() + budget;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
pub fn signal(target: &str, kind: &str) -> bool {
    let Ok(mut child) = Command::new("/bin/kill")
        .args([kind, "--", target])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Ok(Some(status)) = wait(&mut child, Duration::from_secs(5)) {
        return status.success();
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

pub fn bounded_output(cmd: &mut Command) -> Output {
    // File capture avoids blocking on a full pipe or a descendant holding it open.
    let mut stdout = tempfile::tempfile().unwrap();
    let mut stderr = tempfile::tempfile().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().unwrap())
        .stderr(stderr.try_clone().unwrap())
        .spawn()
        .unwrap();
    let status = match wait(&mut child, Duration::from_secs(60)) {
        Ok(Some(status)) => status,
        result => {
            #[cfg(unix)]
            signal(&format!("-{}", child.id()), "-KILL");
            let _ = child.kill();
            let _ = child.wait();
            panic!("command failed to finish within 60s: {result:?}");
        }
    };
    let read = |file: &mut std::fs::File| {
        file.rewind().unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    };
    Output {
        status,
        stdout: read(&mut stdout),
        stderr: read(&mut stderr),
    }
}
